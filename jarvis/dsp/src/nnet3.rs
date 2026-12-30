//! Потоковый распознаватель коротких команд (Kaldi `<Nnet3>` Q16 SVDF + Chen14).
//!
//! Читает штатную модель команд из `spotter_models/command/` прямо с колонки во время работы
//! (`acoustic_model.nnet`, `words.txt`, `flags.txt`) без проприетарных библиотек и без
//! внешних зависимостей. Проприетарные веса в репозиторий и релиз не входят.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

const SAMPLE_RATE: usize = 16_000;
const WIN_LEN: usize = 400;
const HOP_LEN: usize = 160;
const N_FFT: usize = 512;
const N_MELS: usize = 40;
const F_MIN: f64 = 20.0;
const F_MAX: f64 = 7_600.0;
const PREEMPH: f32 = 0.97;

fn hz_to_mel_kaldi(f: f64) -> f64 {
    1127.0 * (1.0 + f / 700.0).ln()
}

fn mel_to_hz_kaldi(m: f64) -> f64 {
    700.0 * ((m / 1127.0).exp() - 1.0)
}

/// Извлекает 40-мерный log-mel fbank (Kaldi Povey + preemph 0.97 + power spectrum) на каждый кадр 10 мс.
pub struct Fbank {
    ring: [f32; WIN_LEN],
    frame: [f32; N_FFT],
    power: [f32; N_FFT / 2 + 1],
    window: [f32; WIN_LEN],
    mel_sparse: Vec<(usize, Vec<f32>)>,
    fft: crate::Rfft,
    filled: usize,
}

impl Default for Fbank {
    fn default() -> Self {
        Self::new()
    }
}

impl Fbank {
    pub fn new() -> Self {
        let mut window = [0.0f32; WIN_LEN];
        for (n, w) in window.iter_mut().enumerate() {
            let hann = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / (WIN_LEN - 1) as f64).cos();
            *w = hann.powf(0.85) as f32;
        }
        let bins = N_FFT / 2 + 1;
        let lo = hz_to_mel_kaldi(F_MIN);
        let hi = hz_to_mel_kaldi(F_MAX);
        let pts: Vec<f64> = (0..N_MELS + 2)
            .map(|i| mel_to_hz_kaldi(lo + (hi - lo) * i as f64 / (N_MELS + 1) as f64))
            .collect();
        let mut mel_sparse = Vec::with_capacity(N_MELS);
        for m in 0..N_MELS {
            let (l, c, r) = (pts[m], pts[m + 1], pts[m + 2]);
            let mut first = None;
            let mut weights = Vec::new();
            for b in 0..bins {
                let f = b as f64 * SAMPLE_RATE as f64 / N_FFT as f64;
                let v = if f > l && f < c {
                    (f - l) / (c - l)
                } else if f >= c && f < r {
                    (r - f) / (r - c)
                } else {
                    0.0
                } as f32;
                if v > 0.0 {
                    if first.is_none() {
                        first = Some(b);
                    }
                    weights.push(v);
                } else if first.is_some() && f >= r {
                    break;
                }
            }
            mel_sparse.push((first.unwrap_or(0), weights));
        }
        Self {
            ring: [0.0; WIN_LEN],
            frame: [0.0; N_FFT],
            power: [0.0; N_FFT / 2 + 1],
            window,
            mel_sparse,
            fft: crate::Rfft::new(N_FFT),
            filled: 0,
        }
    }

    pub fn reset(&mut self) {
        self.ring.fill(0.0);
        self.filled = 0;
    }

    /// Подаёт ровно `HOP_LEN` (160) сэмплов. Возвращает `true`, если `out` заполнен (после первых 400 сэмплов).
    pub fn push_hop(&mut self, hop: &[i16], out: &mut [f32; N_MELS]) -> bool {
        debug_assert_eq!(hop.len(), HOP_LEN);
        if self.filled < WIN_LEN {
            let need = WIN_LEN - self.filled;
            if hop.len() <= need {
                for (dst, &s) in self.ring[self.filled..self.filled + hop.len()].iter_mut().zip(hop) {
                    *dst = s as f32;
                }
                self.filled += hop.len();
                if self.filled < WIN_LEN {
                    return false;
                }
            } else {
                let shift = hop.len() - need;
                self.ring.copy_within(shift..self.filled, 0);
                let start = self.filled - shift;
                for (dst, &s) in self.ring[start..WIN_LEN].iter_mut().zip(hop) {
                    *dst = s as f32;
                }
                self.filled = WIN_LEN;
            }
        } else {
            self.ring.copy_within(HOP_LEN..WIN_LEN, 0);
            for (dst, &s) in self.ring[WIN_LEN - HOP_LEN..WIN_LEN].iter_mut().zip(hop) {
                *dst = s as f32;
            }
        }

        let mean = self.ring.iter().sum::<f32>() / WIN_LEN as f32;
        self.frame[0] = (self.ring[0] - mean) * (1.0 - PREEMPH) * self.window[0];
        let mut prev = self.ring[0] - mean;
        for i in 1..WIN_LEN {
            let cur = self.ring[i] - mean;
            self.frame[i] = (cur - PREEMPH * prev) * self.window[i];
            prev = cur;
        }
        self.frame[WIN_LEN..].fill(0.0);

        self.fft.power(&self.frame, &mut self.power);
        for (m, (start, weights)) in self.mel_sparse.iter().enumerate() {
            let mut sum = 0.0f32;
            let slice = &self.power[*start..*start + weights.len()];
            for (&p, &w) in slice.iter().zip(weights) {
                sum += p * w;
            }
            out[m] = sum.max(f32::EPSILON).ln();
        }
        true
    }
}

enum LayerData {
    Bias(Vec<f32>),
    Scale(Vec<f32>),
    Affine {
        rows: usize,
        cols: usize,
        weights: Vec<f32>, // [rows][cols]
        bias: Vec<f32>,
    },
    Conv {
        channels: usize,
        kernel: usize,
        right_ctx: usize,
        weights: Vec<f32>, // [channels][kernel]
        bias: Vec<f32>,
    },
    HardSwish {
        dim: usize,
    },
    Softmax {
        dim: usize,
    },
}

struct Node {
    input_idx: Option<usize>, // None => model input
    layer_idx: usize,
    out_dim: usize,
}

/// Разобранная граф-модель Kaldi `<Nnet3>`.
pub struct Nnet3Model {
    input_dim: usize,
    layers: Vec<LayerData>,
    nodes: Vec<Node>,
    outputs: Vec<usize>,
    total_out_dim: usize,
}

struct BinCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinCursor<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.data.len() && self.data[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn find_bytes(&mut self, needle: &[u8]) -> Result<(), String> {
        let found = self.data[self.pos..]
            .windows(needle.len())
            .position(|w| w == needle)
            .ok_or_else(|| format!("nnet3: не найден тег {}", String::from_utf8_lossy(needle)))?;
        self.pos += found + needle.len();
        Ok(())
    }

    fn read_token(&mut self) -> Result<&'a [u8], String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.data.len() && !self.data[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        if self.pos == start {
            return Err("nnet3: неожиданный конец файла".into());
        }
        Ok(&self.data[start..self.pos])
    }

    fn read_i32_bin(&mut self) -> Result<i32, String> {
        self.skip_ws();
        if self.pos + 5 > self.data.len() {
            return Err("nnet3: обрыв при чтении i32".into());
        }
        let sz = self.data[self.pos];
        if sz != 4 {
            return Err(format!("nnet3: ожидалось 4 байта i32, получено {sz}"));
        }
        self.pos += 1;
        let v = i32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    fn read_f32_bin(&mut self) -> Result<f32, String> {
        self.skip_ws();
        if self.pos + 5 > self.data.len() {
            return Err("nnet3: обрыв при чтении f32".into());
        }
        let sz = self.data[self.pos];
        if sz != 4 {
            return Err(format!("nnet3: ожидалось 4 байта f32, получено {sz}"));
        }
        self.pos += 1;
        let v = f32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    fn read_fv(&mut self) -> Result<Vec<f32>, String> {
        let tok = self.read_token()?;
        if tok != b"FV" {
            return Err(format!("nnet3: ожидался FV, получено {}", String::from_utf8_lossy(tok)));
        }
        let len = self.read_i32_bin()?;
        if len < 0 || len as usize > 1_000_000 {
            return Err(format!("nnet3: некорректная длина FV ({len})"));
        }
        let n = len as usize;
        let bytes = n.checked_mul(4).ok_or("nnet3: переполнение FV")?;
        if self.pos + bytes > self.data.len() {
            return Err("nnet3: обрыв массива FV".into());
        }
        let mut out = Vec::with_capacity(n);
        for chunk in self.data[self.pos..self.pos + bytes].chunks_exact(4) {
            out.push(f32::from_le_bytes(chunk.try_into().unwrap()));
        }
        self.pos += bytes;
        Ok(out)
    }

    fn read_sim_scaled(&mut self, scale: f32) -> Result<(usize, usize, Vec<f32>), String> {
        let tok = self.read_token()?;
        if tok != b"SIM" {
            return Err(format!("nnet3: ожидался SIM, получено {}", String::from_utf8_lossy(tok)));
        }
        let rows = self.read_i32_bin()?;
        let cols = self.read_i32_bin()?;
        if rows <= 0 || cols <= 0 || rows > 100_000 || cols > 100_000 {
            return Err(format!("nnet3: некорректный размер SIM ({rows}x{cols})"));
        }
        let (r, c) = (rows as usize, cols as usize);
        let elems = r.checked_mul(c).ok_or("nnet3: переполнение SIM")?;
        let bytes = elems.checked_mul(2).ok_or("nnet3: переполнение SIM байт")?;
        if self.pos + bytes > self.data.len() {
            return Err("nnet3: обрыв матрицы SIM".into());
        }
        let mut out = Vec::with_capacity(elems);
        for chunk in self.data[self.pos..self.pos + bytes].chunks_exact(2) {
            out.push(i16::from_le_bytes([chunk[0], chunk[1]]) as f32 * scale);
        }
        self.pos += bytes;
        Ok((r, c, out))
    }
}

fn parse_attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    line.split_whitespace()
        .find_map(|tok| tok.strip_prefix(&prefix))
}

impl Nnet3Model {
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        let header_end = data
            .windows(b"<NumComponents>".len())
            .position(|w| w == b"<NumComponents>")
            .ok_or("nnet3: нет <NumComponents>")?;
        let cfg = std::str::from_utf8(&data[..header_end])
            .map_err(|_| "nnet3: заголовок не UTF-8")?;
        if !cfg.contains("<Nnet3>") {
            return Err("nnet3: отсутствует заголовок <Nnet3>".into());
        }

        let mut input_name = String::new();
        let mut input_dim = 0usize;
        let mut raw_nodes: Vec<(String, String, String)> = Vec::new();
        let mut output_names: Vec<String> = Vec::new();

        for line in cfg.lines() {
            let line = line.trim();
            if line.starts_with("input-node ") {
                input_name = parse_attr(line, "name").unwrap_or("input").to_string();
                input_dim = parse_attr(line, "dim")
                    .and_then(|s| s.parse().ok())
                    .ok_or("nnet3: не указана размерность input-node")?;
            } else if line.starts_with("component-node ") {
                let name = parse_attr(line, "name")
                    .ok_or("nnet3: нет name у component-node")?
                    .to_string();
                let comp = parse_attr(line, "component")
                    .ok_or("nnet3: нет component у component-node")?
                    .to_string();
                let inp = parse_attr(line, "input")
                    .ok_or("nnet3: нет input у component-node")?
                    .to_string();
                raw_nodes.push((name, comp, inp));
            } else if line.starts_with("output-node ") {
                if let Some(expr) = parse_attr(line, "input") {
                    if let Some(inner) = expr.strip_prefix("Append(") {
                        // Append(a, b) spans whitespace across tokens
                        let rest = line
                            .split_once("Append(")
                            .and_then(|(_, r)| r.split_once(')'))
                            .map(|(inside, _)| inside)
                            .unwrap_or(inner);
                        output_names = rest
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    } else {
                        output_names = vec![expr.to_string()];
                    }
                }
            }
        }
        if input_dim != N_MELS {
            return Err(format!("nnet3: ожидалось dim={N_MELS}, получено {input_dim}"));
        }
        if output_names.is_empty() {
            return Err("nnet3: не найден output-node".into());
        }

        let mut cur = BinCursor::new(data, header_end + b"<NumComponents>".len());
        let num_comp = cur.read_i32_bin()?;
        if num_comp <= 0 || num_comp > 2000 {
            return Err(format!("nnet3: некорректное число компонентов ({num_comp})"));
        }

        let mut comp_map: HashMap<String, usize> = HashMap::new();
        let mut layers: Vec<LayerData> = Vec::with_capacity(num_comp as usize);
        for _ in 0..num_comp {
            let tag = cur.read_token()?;
            if tag != b"<ComponentName>" {
                return Err(format!("nnet3: ожидался <ComponentName>, получено {}", String::from_utf8_lossy(tag)));
            }
            let name = std::str::from_utf8(cur.read_token()?)
                .map_err(|_| "nnet3: имя компонента не UTF-8")?
                .to_string();
            let ctype = std::str::from_utf8(cur.read_token()?)
                .map_err(|_| "nnet3: тип компонента не UTF-8")?;
            let layer = match ctype {
                "<FixedBiasComponent>" => {
                    cur.find_bytes(b"<Bias>")?;
                    let b = cur.read_fv()?;
                    cur.find_bytes(b"</FixedBiasComponent>")?;
                    LayerData::Bias(b)
                }
                "<FixedScaleComponent>" => {
                    cur.find_bytes(b"<Scales>")?;
                    let s = cur.read_fv()?;
                    cur.find_bytes(b"</FixedScaleComponent>")?;
                    LayerData::Scale(s)
                }
                "<Q16FixedAffineComponent>" => {
                    cur.find_bytes(b"<S>")?;
                    let s = cur.read_f32_bin()?;
                    cur.find_bytes(b"<LinearParams>")?;
                    let (rows, cols, weights) = cur.read_sim_scaled(s)?;
                    cur.find_bytes(b"<BiasParams>")?;
                    let bias = cur.read_fv()?;
                    if bias.len() != rows {
                        return Err("nnet3: размер BiasParams не совпал с LinearParams".into());
                    }
                    cur.find_bytes(b"</Q16FixedAffineComponent>")?;
                    LayerData::Affine { rows, cols, weights, bias }
                }
                "<Q16GroupConvCorouComponent>" => {
                    cur.find_bytes(b"<S>")?;
                    let s = cur.read_f32_bin()?;
                    cur.find_bytes(b"<LinearParams>")?;
                    let (channels, kernel, weights) = cur.read_sim_scaled(s)?;
                    cur.find_bytes(b"<BiasParams>")?;
                    let bias = cur.read_fv()?;
                    if bias.len() != channels {
                        return Err("nnet3: размер BiasParams не совпал с каналами svdf".into());
                    }
                    cur.find_bytes(b"<ContextParam>")?;
                    let rc = cur.read_i32_bin()?;
                    if rc < 0 || rc as usize >= kernel {
                        return Err(format!("nnet3: некорректный ContextParam ({rc}) для kernel={kernel}"));
                    }
                    cur.find_bytes(b"</Q16GroupConvCorouComponent>")?;
                    LayerData::Conv {
                        channels,
                        kernel,
                        right_ctx: rc as usize,
                        weights,
                        bias,
                    }
                }
                "<hardswish>" => {
                    cur.find_bytes(b"</hardswish>")?;
                    LayerData::HardSwish { dim: 0 }
                }
                "<SoftmaxComponent>" => {
                    cur.find_bytes(b"<Dim>")?;
                    let dim = cur.read_i32_bin()?;
                    if dim <= 0 || dim > 10_000 {
                        return Err(format!("nnet3: некорректный Dim у Softmax ({dim})"));
                    }
                    cur.find_bytes(b"</SoftmaxComponent>")?;
                    LayerData::Softmax { dim: dim as usize }
                }
                other => return Err(format!("nnet3: неподдерживаемый компонент {other}")),
            };
            comp_map.insert(name, layers.len());
            layers.push(layer);
        }

        let mut node_idx_by_name: HashMap<String, usize> = HashMap::new();
        let mut nodes: Vec<Node> = Vec::with_capacity(raw_nodes.len());
        for (name, comp, inp) in raw_nodes {
            let input_idx = if inp == input_name {
                None
            } else {
                Some(
                    *node_idx_by_name
                        .get(&inp)
                        .ok_or_else(|| format!("nnet3: неизвестный вход {inp} для {name}"))?,
                )
            };
            let prev_dim = match input_idx {
                None => input_dim,
                Some(idx) => nodes[idx].out_dim,
            };
            let layer_idx = *comp_map
                .get(&comp)
                .ok_or_else(|| format!("nnet3: компонент {comp} не найден"))?;
            let out_dim = match &mut layers[layer_idx] {
                LayerData::Bias(b) => {
                    if b.len() != prev_dim {
                        return Err(format!("nnet3: размер bias ({}) != входа ({prev_dim})", b.len()));
                    }
                    b.len()
                }
                LayerData::Scale(s) => {
                    if s.len() != prev_dim {
                        return Err(format!("nnet3: размер scale ({}) != входа ({prev_dim})", s.len()));
                    }
                    s.len()
                }
                LayerData::Affine { rows, cols, .. } => {
                    if *cols != prev_dim {
                        return Err(format!("nnet3: размер affine cols ({cols}) != входа ({prev_dim})"));
                    }
                    *rows
                }
                LayerData::Conv { channels, .. } => {
                    if *channels != prev_dim {
                        return Err(format!("nnet3: размер conv channels ({channels}) != входа ({prev_dim})"));
                    }
                    *channels
                }
                LayerData::HardSwish { dim } => {
                    *dim = prev_dim;
                    prev_dim
                }
                LayerData::Softmax { dim } => {
                    if *dim != prev_dim {
                        return Err(format!("nnet3: размер softmax ({dim}) != входа ({prev_dim})"));
                    }
                    *dim
                }
            };
            node_idx_by_name.insert(name, nodes.len());
            nodes.push(Node { input_idx, layer_idx, out_dim });
        }

        let mut outputs = Vec::with_capacity(output_names.len());
        let mut total_out_dim = 0usize;
        for name in output_names {
            let idx = *node_idx_by_name
                .get(&name)
                .ok_or_else(|| format!("nnet3: выход {name} не найден"))?;
            total_out_dim += nodes[idx].out_dim;
            outputs.push(idx);
        }

        Ok(Self {
            input_dim,
            layers,
            nodes,
            outputs,
            total_out_dim,
        })
    }

    pub fn input_dim(&self) -> usize {
        self.input_dim
    }

    pub fn output_dim(&self) -> usize {
        self.total_out_dim
    }
}

/// Потоковое состояние `<Nnet3>` без аллокаций на каждый кадр.
pub struct Nnet3State<'a> {
    model: &'a Nnet3Model,
    acts: Vec<Vec<f32>>,
    conv_rings: HashMap<usize, Vec<f32>>,
    conv_primed: HashMap<usize, bool>,
    out_buf: Vec<f32>,
}

impl<'a> Nnet3State<'a> {
    pub fn new(model: &'a Nnet3Model) -> Self {
        let acts = model.nodes.iter().map(|n| vec![0.0f32; n.out_dim]).collect();
        let mut conv_rings = HashMap::new();
        let mut conv_primed = HashMap::new();
        for (idx, n) in model.nodes.iter().enumerate() {
            if let LayerData::Conv { channels, kernel, .. } = &model.layers[n.layer_idx] {
                conv_rings.insert(idx, vec![0.0f32; channels * kernel]);
                conv_primed.insert(idx, false);
            }
        }
        Self {
            model,
            acts,
            conv_rings,
            conv_primed,
            out_buf: vec![0.0f32; model.total_out_dim],
        }
    }

    pub fn reset(&mut self) {
        for a in &mut self.acts {
            a.fill(0.0);
        }
        for r in self.conv_rings.values_mut() {
            r.fill(0.0);
        }
        for primed in self.conv_primed.values_mut() {
            *primed = false;
        }
        self.out_buf.fill(0.0);
    }

    /// Обрабатывает один 10-мс кадр признаков. Задержка равна сумме правых контекстов `svdf_times`.
    pub fn step_frame(&mut self, feat: &[f32]) -> &[f32] {
        debug_assert_eq!(feat.len(), self.model.input_dim);
        for node_idx in 0..self.model.nodes.len() {
            let node = &self.model.nodes[node_idx];
            let layer = &self.model.layers[node.layer_idx];
            // Безопасно разводим чтение предыдущего узла и запись в текущий.
            let (in_ptr, in_len) = match node.input_idx {
                None => (feat.as_ptr(), feat.len()),
                Some(prev) => (self.acts[prev].as_ptr(), self.acts[prev].len()),
            };
            let inp = unsafe { std::slice::from_raw_parts(in_ptr, in_len) };
            let out = &mut self.acts[node_idx];
            match layer {
                LayerData::Bias(b) => {
                    for ((o, &x), &bv) in out.iter_mut().zip(inp).zip(b) {
                        *o = x + bv;
                    }
                }
                LayerData::Scale(s) => {
                    for ((o, &x), &sv) in out.iter_mut().zip(inp).zip(s) {
                        *o = x * sv;
                    }
                }
                LayerData::Affine { rows, cols, weights, bias } => {
                    for r in 0..*rows {
                        let row_w = &weights[r * cols..(r + 1) * cols];
                        out[r] = bias[r] + crate::dot(row_w, inp);
                    }
                }
                LayerData::Conv { channels, kernel, weights, bias, .. } => {
                    let ring = self.conv_rings.get_mut(&node_idx).unwrap();
                    let primed = self.conv_primed.get_mut(&node_idx).unwrap();
                    let k = *kernel;
                    if !*primed {
                        for c in 0..*channels {
                            ring[c * k..(c + 1) * k].fill(inp[c]);
                        }
                        *primed = true;
                    } else {
                        for c in 0..*channels {
                            let base = c * k;
                            ring.copy_within(base + 1..base + k, base);
                            ring[base + k - 1] = inp[c];
                        }
                    }
                    for c in 0..*channels {
                        let base = c * k;
                        out[c] = bias[c] + crate::dot(&weights[base..base + k], &ring[base..base + k]);
                    }
                }
                LayerData::HardSwish { .. } => {
                    for (o, &x) in out.iter_mut().zip(inp) {
                        *o = x * (x + 3.0).clamp(0.0, 6.0) * (1.0 / 6.0);
                    }
                }
                LayerData::Softmax { .. } => {
                    let max_v = inp.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    let mut sum = 0.0f32;
                    for (o, &x) in out.iter_mut().zip(inp) {
                        let e = (x - max_v).exp();
                        *o = e;
                        sum += e;
                    }
                    let inv = if sum > 0.0 { 1.0 / sum } else { 0.0 };
                    for o in out.iter_mut() {
                        *o *= inv;
                    }
                }
            }
        }
        let mut off = 0usize;
        for &out_idx in &self.model.outputs {
            let src = &self.acts[out_idx];
            self.out_buf[off..off + src.len()].copy_from_slice(src);
            off += src.len();
        }
        &self.out_buf
    }
}

#[derive(Clone)]
struct CmdSpec {
    phrase: String,
    ids: Vec<usize>,
    default_thr: f32,
}

/// Полный потоковый распознаватель команд поверх `Fbank` + `<Nnet3>` + Chen14.
pub struct CommandSpotter {
    fbank: Fbank,
    model: Box<Nnet3Model>,
    // self-referential avoided cleanly by keeping state boxed via unsafe-free owned buffers
    acts: Vec<Vec<f32>>,
    conv_rings: Vec<(usize, Vec<f32>, bool)>, // (node_idx, ring, primed)
    out_buf: Vec<f32>,
    pcm_carry: Vec<i16>,
    feat_buf: [f32; N_MELS],
    commands: Vec<CmdSpec>,
    smooth_ring: Vec<Vec<f32>>,
    smooth_sum: Vec<f32>,
    smooth_pos: usize,
    smooth_filled: usize,
    max_ring: Vec<Vec<f32>>,
    max_pos: usize,
    max_filled: usize,
    cooldown_frames: usize,
    cooldown: usize,
    zero_after_hit: bool,
    stop_thr: Option<f32>,
    pause_thr: Option<f32>,
    words: HashSet<String>,
}

fn parse_words_file(text: &str) -> Result<HashMap<usize, String>, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let Some((word, id_s)) = line.trim().rsplit_once(char::is_whitespace) else {
            continue;
        };
        if let Ok(id) = id_s.trim().parse::<usize>() {
            map.insert(id, word.trim().to_lowercase());
        }
    }
    if map.is_empty() {
        return Err("words.txt пуст".into());
    }
    Ok(map)
}

fn parse_flags_map(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(k), Some(v)) = (parts.next(), parts.next()) else {
            continue;
        };
        map.insert(k.to_string(), v.to_string());
    }
    map
}

impl CommandSpotter {
    pub fn load(model_dir: &Path) -> Result<Self, String> {
        let nnet_bytes = std::fs::read(model_dir.join("acoustic_model.nnet"))
            .map_err(|e| format!("acoustic_model.nnet: {e}"))?;
        let words_text = std::fs::read_to_string(model_dir.join("words.txt"))
            .map_err(|e| format!("words.txt: {e}"))?;
        let flags_text = std::fs::read_to_string(model_dir.join("flags.txt"))
            .map_err(|e| format!("flags.txt: {e}"))?;
        Self::from_parts(&nnet_bytes, &words_text, &flags_text)
    }

    pub fn from_parts(nnet_bytes: &[u8], words_text: &str, flags_text: &str) -> Result<Self, String> {
        let model = Box::new(Nnet3Model::from_bytes(nnet_bytes)?);
        let id_to_word = parse_words_file(words_text)?;
        let flags = parse_flags_map(flags_text);

        let cmd_str = flags
            .get("commands")
            .ok_or("flags.txt: отсутствует commands")?;
        let thr_str = flags
            .get("thresholds")
            .or_else(|| flags.get("subthresholds"))
            .ok_or("flags.txt: отсутствует thresholds")?;
        let thrs: Vec<f32> = thr_str
            .split(':')
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();

        let mut commands = Vec::new();
        for (idx, spec) in cmd_str.split(':').enumerate() {
            let ids: Vec<usize> = spec
                .split(',')
                .filter_map(|s| s.trim().parse::<usize>().ok())
                .collect();
            if ids.is_empty() || ids.iter().any(|&id| id >= model.output_dim()) {
                continue;
            }
            let phrase = ids
                .iter()
                .filter_map(|id| id_to_word.get(id).map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            if phrase.is_empty() {
                continue;
            }
            let default_thr = thrs.get(idx).copied().unwrap_or(0.5);
            commands.push(CmdSpec { phrase, ids, default_thr });
        }
        if commands.is_empty() {
            return Err("flags.txt: не удалось разобрать ни одной команды".into());
        }

        let w_smooth: usize = flags
            .get("w-smooth")
            .and_then(|s| s.parse().ok())
            .unwrap_or(8)
            .clamp(1, 100);
        let w_max: usize = flags
            .get("w-max")
            .and_then(|s| s.parse().ok())
            .unwrap_or(60)
            .clamp(1, 300);
        let cooldown_frames: usize = flags
            .get("interval-after-last-activation")
            .and_then(|s| s.parse().ok())
            .unwrap_or(25)
            .min(500);
        let zero_after_hit = flags
            .get("zeroing-confidence-buffer-after-hit")
            .map(|s| s.eq_ignore_ascii_case("true"))
            .unwrap_or(true);

        let acts = model.nodes.iter().map(|n| vec![0.0f32; n.out_dim]).collect();
        let mut conv_rings = Vec::new();
        for (idx, n) in model.nodes.iter().enumerate() {
            if let LayerData::Conv { channels, kernel, .. } = &model.layers[n.layer_idx] {
                conv_rings.push((idx, vec![0.0f32; channels * kernel], false));
            }
        }
        let out_dim = model.output_dim();
        let words: HashSet<String> = id_to_word
            .values()
            .filter(|w| *w != "sil" && !w.starts_with("sil"))
            .cloned()
            .collect();

        Ok(Self {
            fbank: Fbank::new(),
            model,
            acts,
            conv_rings,
            out_buf: vec![0.0f32; out_dim],
            pcm_carry: Vec::with_capacity(HOP_LEN * 2),
            feat_buf: [0.0; N_MELS],
            commands,
            smooth_ring: vec![vec![0.0f32; out_dim]; w_smooth],
            smooth_sum: vec![0.0f32; out_dim],
            smooth_pos: 0,
            smooth_filled: 0,
            max_ring: vec![vec![0.0f32; out_dim]; w_max],
            max_pos: 0,
            max_filled: 0,
            cooldown_frames,
            cooldown: 0,
            zero_after_hit,
            stop_thr: None,
            pause_thr: None,
            words,
        })
    }

    pub fn words(&self) -> &HashSet<String> {
        &self.words
    }

    /// Переопределяет пороги срабатывания «стоп»/«хватит» и «пауза» (`None` — значения из `flags.txt`).
    pub fn set_stop_thresholds(&mut self, stop_thr: Option<f32>, pause_thr: Option<f32>) {
        self.stop_thr = stop_thr;
        self.pause_thr = pause_thr;
    }

    pub fn reset(&mut self) {
        self.fbank.reset();
        for a in &mut self.acts {
            a.fill(0.0);
        }
        for (_, ring, primed) in &mut self.conv_rings {
            ring.fill(0.0);
            *primed = false;
        }
        self.out_buf.fill(0.0);
        self.pcm_carry.clear();
        self.clear_confidence_buffers();
        self.cooldown = 0;
    }

    fn clear_confidence_buffers(&mut self) {
        for r in &mut self.smooth_ring {
            r.fill(0.0);
        }
        self.smooth_sum.fill(0.0);
        self.smooth_pos = 0;
        self.smooth_filled = 0;
        for r in &mut self.max_ring {
            r.fill(0.0);
        }
        self.max_pos = 0;
        self.max_filled = 0;
    }

    fn step_nnet(&mut self) {
        let mut ring_cursor = 0usize;
        for node_idx in 0..self.model.nodes.len() {
            let node = &self.model.nodes[node_idx];
            let layer = &self.model.layers[node.layer_idx];
            let (in_ptr, in_len) = match node.input_idx {
                None => (self.feat_buf.as_ptr(), self.feat_buf.len()),
                Some(prev) => (self.acts[prev].as_ptr(), self.acts[prev].len()),
            };
            let inp = unsafe { std::slice::from_raw_parts(in_ptr, in_len) };
            let out = &mut self.acts[node_idx];
            match layer {
                LayerData::Bias(b) => {
                    for ((o, &x), &bv) in out.iter_mut().zip(inp).zip(b) {
                        *o = x + bv;
                    }
                }
                LayerData::Scale(s) => {
                    for ((o, &x), &sv) in out.iter_mut().zip(inp).zip(s) {
                        *o = x * sv;
                    }
                }
                LayerData::Affine { rows, cols, weights, bias } => {
                    for r in 0..*rows {
                        let row_w = &weights[r * cols..(r + 1) * cols];
                        out[r] = bias[r] + crate::dot(row_w, inp);
                    }
                }
                LayerData::Conv { channels, kernel, weights, bias, .. } => {
                    let (_, ring, primed) = &mut self.conv_rings[ring_cursor];
                    ring_cursor += 1;
                    let k = *kernel;
                    if !*primed {
                        for c in 0..*channels {
                            ring[c * k..(c + 1) * k].fill(inp[c]);
                        }
                        *primed = true;
                    } else {
                        for c in 0..*channels {
                            let base = c * k;
                            ring.copy_within(base + 1..base + k, base);
                            ring[base + k - 1] = inp[c];
                        }
                    }
                    for c in 0..*channels {
                        let base = c * k;
                        out[c] = bias[c] + crate::dot(&weights[base..base + k], &ring[base..base + k]);
                    }
                }
                LayerData::HardSwish { .. } => {
                    for (o, &x) in out.iter_mut().zip(inp) {
                        *o = x * (x + 3.0).clamp(0.0, 6.0) * (1.0 / 6.0);
                    }
                }
                LayerData::Softmax { .. } => {
                    let max_v = inp.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    let mut sum = 0.0f32;
                    for (o, &x) in out.iter_mut().zip(inp) {
                        let e = (x - max_v).exp();
                        *o = e;
                        sum += e;
                    }
                    let inv = if sum > 0.0 { 1.0 / sum } else { 0.0 };
                    for o in out.iter_mut() {
                        *o *= inv;
                    }
                }
            }
        }
        let mut off = 0usize;
        for &out_idx in &self.model.outputs {
            let src = &self.acts[out_idx];
            self.out_buf[off..off + src.len()].copy_from_slice(src);
            off += src.len();
        }
    }

    fn effective_threshold(&self, cmd: &CmdSpec) -> f32 {
        match cmd.phrase.as_str() {
            "стоп" | "хватит" => self.stop_thr.unwrap_or(cmd.default_thr),
            "пауза" => self.pause_thr.unwrap_or(cmd.default_thr),
            _ => cmd.default_thr,
        }
    }

    fn max_at(&self, chronological_idx: usize, class_id: usize) -> f32 {
        let len = self.max_ring.len();
        let slot = if self.max_filled < len {
            chronological_idx
        } else {
            (self.max_pos + chronological_idx) % len
        };
        self.max_ring[slot][class_id]
    }

    fn score_command(&self, ids: &[usize]) -> f32 {
        if ids.is_empty() || self.smooth_filled == 0 {
            return 0.0;
        }
        let denom = self.smooth_filled as f32;
        if ids.len() == 1 {
            return self.smooth_sum[ids[0]] / denom;
        }
        let mut dp = vec![0.0f32; ids.len()];
        for t in 0..self.max_filled {
            for (j, &cid) in ids.iter().enumerate() {
                let p = self.max_at(t, cid);
                if j == 0 {
                    if p > dp[0] {
                        dp[0] = p;
                    }
                } else {
                    let cand = dp[j - 1] * p;
                    if cand > dp[j] {
                        dp[j] = cand;
                    }
                }
            }
        }
        let prod = dp[ids.len() - 1];
        if prod <= 0.0 {
            0.0
        } else {
            prod.powf(1.0 / ids.len() as f32)
        }
    }

    fn is_priority_stop(phrase: &str) -> bool {
        matches!(phrase, "стоп" | "хватит" | "пауза")
    }

    fn process_hop(&mut self, hop: &[i16]) -> Option<(String, f32)> {
        if !self.fbank.push_hop(hop, &mut self.feat_buf) {
            return None;
        }
        self.step_nnet();

        // Update moving average ring
        let w_smooth = self.smooth_ring.len();
        let dim = self.out_buf.len();
        let old = &mut self.smooth_ring[self.smooth_pos];
        for c in 0..dim {
            self.smooth_sum[c] = (self.smooth_sum[c] - old[c] + self.out_buf[c]).max(0.0);
            old[c] = self.out_buf[c];
        }
        self.smooth_pos = (self.smooth_pos + 1) % w_smooth;
        if self.smooth_filled < w_smooth {
            self.smooth_filled += 1;
        }

        // Update sliding window max ring with smoothed posteriors
        let denom = self.smooth_filled as f32;
        let slot = &mut self.max_ring[self.max_pos];
        for c in 0..dim {
            slot[c] = self.smooth_sum[c] / denom;
        }
        self.max_pos = (self.max_pos + 1) % self.max_ring.len();
        if self.max_filled < self.max_ring.len() {
            self.max_filled += 1;
        }

        if self.cooldown > 0 {
            self.cooldown -= 1;
            return None;
        }

        let mut best: Option<(usize, f32)> = None;
        for (i, cmd) in self.commands.iter().enumerate() {
            let thr = self.effective_threshold(cmd);
            let score = self.score_command(&cmd.ids);
            if score >= thr {
                let replace = match best {
                    None => true,
                    Some((bi, bs)) => {
                        let p_new = Self::is_priority_stop(&cmd.phrase);
                        let p_old = Self::is_priority_stop(&self.commands[bi].phrase);
                        (score > bs + 1e-4) || ((score - bs).abs() <= 1e-4 && p_new && !p_old)
                    }
                };
                if replace {
                    best = Some((i, score));
                }
            }
        }
        let (idx, score) = best?;
        let phrase = self.commands[idx].phrase.clone();
        self.cooldown = self.cooldown_frames;
        if self.zero_after_hit {
            self.clear_confidence_buffers();
        }
        Some((phrase, score))
    }

    /// Подаёт моно PCM 16 кГц s16le произвольной длины; возвращает сработавшие команды.
    pub fn feed(&mut self, pcm: &[i16]) -> Vec<(String, f32)> {
        self.pcm_carry.extend_from_slice(pcm);
        let mut hits = Vec::new();
        let mut off = 0usize;
        while off + HOP_LEN <= self.pcm_carry.len() {
            let hop: [i16; HOP_LEN] = self.pcm_carry[off..off + HOP_LEN].try_into().unwrap();
            off += HOP_LEN;
            if let Some(hit) = self.process_hop(&hop) {
                hits.push(hit);
            }
        }
        if off > 0 {
            self.pcm_carry.drain(..off);
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_fv(out: &mut Vec<u8>, vals: &[f32]) {
        out.extend_from_slice(b"FV \x04");
        out.extend_from_slice(&(vals.len() as i32).to_le_bytes());
        for &v in vals {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn push_sim(out: &mut Vec<u8>, scale: f32, vals_i16: &[i16], rows: i32, cols: i32) {
        out.extend_from_slice(b"<S> \x04");
        out.extend_from_slice(&scale.to_le_bytes());
        out.extend_from_slice(b" <LinearParams> SIM \x04");
        out.extend_from_slice(&rows.to_le_bytes());
        out.extend_from_slice(b" \x04");
        out.extend_from_slice(&cols.to_le_bytes());
        out.push(b' ');
        for &v in vals_i16 {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn build_synthetic_nnet(stop_bias: f32, pair_bias: f32) -> Vec<u8> {
        let mut b = Vec::new();
        let cfg = concat!(
            "<Nnet3> \n",
            "input-node name=input dim=40\n",
            "component-node name=cmvn_add_0 component=cmvn_add_0 input=input\n",
            "component-node name=cmvn_mul_1 component=cmvn_mul_1 input=cmvn_add_0\n",
            "component-node name=conv_2 component=conv_2 input=cmvn_mul_1\n",
            "component-node name=hs_3 component=hs_3 input=conv_2\n",
            "component-node name=head_a component=head_a input=hs_3\n",
            "component-node name=head_b component=head_b input=hs_3\n",
            "component-node name=sm_a component=sm_a input=head_a\n",
            "component-node name=sm_b component=sm_b input=head_b\n",
            "output-node name=output input=Append(sm_a, sm_b) objective=linear\n",
            "<NumComponents> \x04",
        );
        b.extend_from_slice(cfg.as_bytes());
        b.extend_from_slice(&8i32.to_le_bytes());

        b.extend_from_slice(b" <ComponentName> cmvn_add_0 <FixedBiasComponent> <Bias> ");
        push_fv(&mut b, &[0.0; 40]);
        b.extend_from_slice(b" </FixedBiasComponent>");

        b.extend_from_slice(b" <ComponentName> cmvn_mul_1 <FixedScaleComponent> <Scales> ");
        push_fv(&mut b, &[1.0; 40]);
        b.extend_from_slice(b" </FixedScaleComponent>");

        b.extend_from_slice(b" <ComponentName> conv_2 <Q16GroupConvCorouComponent> ");
        push_sim(&mut b, 0.0, &[0i16; 40 * 3], 40, 3);
        b.extend_from_slice(b" <BiasParams> ");
        push_fv(&mut b, &[1.0; 40]);
        b.extend_from_slice(b" <ContextParam> \x04");
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(b" </Q16GroupConvCorouComponent>");

        b.extend_from_slice(b" <ComponentName> hs_3 <hardswish> </hardswish>");

        b.extend_from_slice(b" <ComponentName> head_a <Q16FixedAffineComponent> ");
        push_sim(&mut b, 0.0, &[0i16; 3 * 40], 3, 40);
        b.extend_from_slice(b" <BiasParams> ");
        push_fv(&mut b, &[0.0, stop_bias, -5.0]);
        b.extend_from_slice(b" </Q16FixedAffineComponent>");

        b.extend_from_slice(b" <ComponentName> head_b <Q16FixedAffineComponent> ");
        push_sim(&mut b, 0.0, &[0i16; 2 * 40], 2, 40);
        b.extend_from_slice(b" <BiasParams> ");
        push_fv(&mut b, &[pair_bias, pair_bias]);
        b.extend_from_slice(b" </Q16FixedAffineComponent>");

        b.extend_from_slice(b" <ComponentName> sm_a <SoftmaxComponent> <Dim> \x04");
        b.extend_from_slice(&3i32.to_le_bytes());
        b.extend_from_slice(b" </SoftmaxComponent>");

        b.extend_from_slice(b" <ComponentName> sm_b <SoftmaxComponent> <Dim> \x04");
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(b" </SoftmaxComponent> </Nnet3>");
        b
    }

    #[test]
    fn nnet3_parses_all_components_and_appends_softmax_heads() {
        let raw = build_synthetic_nnet(5.0, 0.0);
        let model = Nnet3Model::from_bytes(&raw).unwrap();
        assert_eq!(model.input_dim(), 40);
        assert_eq!(model.output_dim(), 5);
        let mut st = Nnet3State::new(&model);
        let out = st.step_frame(&[0.5; 40]);
        assert!(out[1] > 0.99, "expected stop class ~1.0, got {:?}", out);
        assert!((out[3] - 0.5).abs() < 1e-5 && (out[4] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn command_spotter_handles_thresholds_cooldown_and_multiword() {
        let raw = build_synthetic_nnet(3.0, 2.0);
        let words = "SIL 0\nстоп 1\nпауза 2\nвключи 3\nсвет 4\n";
        let flags = "commands 1:2:3,4\nthresholds 0.7:0.7:0.45\nw-smooth 4\nw-max 8\ninterval-after-last-activation 10\nzeroing-confidence-buffer-after-hit true\n";
        let mut sp = CommandSpotter::from_parts(&raw, words, flags).unwrap();
        assert!(sp.words().contains("стоп"));
        assert!(sp.words().contains("включи"));
        assert!(!sp.words().contains("sil"));

        // With default threshold 0.7, stop logit 3.0 -> prob ~0.95 triggers right after fbank fills.
        let hits = sp.feed(&vec![100i16; HOP_LEN * 12]);
        assert_eq!(hits.len(), 1, "expected 1 hit with cooldown, got {hits:?}");
        assert_eq!(hits[0].0, "стоп");
        assert!(hits[0].1 > 0.9);

        // Raising stop threshold above 0.99 suppresses stop and allows multi-word command (score 0.5 >= 0.45).
        sp.reset();
        sp.set_stop_thresholds(Some(0.995), Some(0.995));
        let hits2 = sp.feed(&vec![100i16; HOP_LEN * 12]);
        assert_eq!(hits2.len(), 1, "expected multi-word hit, got {hits2:?}");
        assert_eq!(hits2[0].0, "включи свет");
    }

    #[test]
    fn fbank_produces_finite_log_mel_features() {
        let mut fb = Fbank::new();
        let mut out = [0.0f32; N_MELS];
        assert!(!fb.push_hop(&[0i16; HOP_LEN], &mut out));
        assert!(!fb.push_hop(&[0i16; HOP_LEN], &mut out));
        let tone: Vec<i16> = (0..HOP_LEN)
            .map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 8000.0) as i16)
            .collect();
        assert!(fb.push_hop(&tone, &mut out));
        assert!(out.iter().all(|v| v.is_finite()));
    }
}
