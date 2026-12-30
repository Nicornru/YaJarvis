//! Полнодуплексная диагностика речи и детекция перебивания поверх WebRTC AEC3 + NS.
//! Модели активации остаются на своих исходных каналах.

use std::{collections::VecDeque, time::{Duration, Instant}};

use jarvis_dsp::echo::CaptureStats;

use super::RATE;
use crate::own_sound::OwnSound;

#[derive(Clone, Copy, Debug)]
pub(super) struct EchoSummary {
    pub avg_erle_db: f64,
    pub avg_in_rms: f64,
    pub avg_out_rms: f64,
    /// Самый громкий кадр после очистки до первого перебивания: запас детектора над остатком эха.
    pub peak_out_rms: f64,
    pub delay_ms: i32,
    pub triggers: u32,
    pub echo_vetos: u32,
    pub spectral_vetos: u32,
    /// Доля ответа, когда эхо убирала сама прошивка и AEC3 не требовался.
    pub firmware_clean: f64,
}

impl std::fmt::Display for EchoSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AEC3+NS, ERLE ~{:.1} дБ, задержка {} мс, эхо ~{:.0}→{:.0} (пик {:.0}), прошивка справилась сама {:.0}%, перебиваний {}, эхосовпадений {} (спектр {})",
            self.avg_erle_db, self.delay_ms, self.avg_in_rms, self.avg_out_rms, self.peak_out_rms,
            self.firmware_clean * 100.0, self.triggers, self.echo_vetos, self.spectral_vetos)
    }
}

pub(super) fn rms(pcm: &[i16]) -> f64 {
    (pcm.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt()
}

// Второй признак тихой речи: повторяющиеся голосовые импульсы (основной тон) в окне 20 мс.
// Отсекает гул, постоянную составляющую, глухой шум и одиночные щелчки.
pub(super) fn voiced(pcm: &[i16]) -> bool {
    if pcm.len() < RATE / 100 {
        return false;
    }
    let level = rms(pcm);
    let peak = super::peak(pcm);
    if level < 40. || peak < 1.62 * level || peak > 7. * level {
        return false;
    }
    let crossings = pcm.windows(2).filter(|p| (p[0] < 0) != (p[1] < 0)).count();
    if crossings < 2 || crossings > pcm.len() / 4 {
        return false;
    }
    for lag in (RATE / 380..=(RATE / 75).min(pcm.len() * 2 / 3)).step_by(2) {
        let (mut ab, mut aa, mut bb) = (0i64, 0i64, 0i64);
        for (&a, &b) in pcm[lag..].iter().zip(pcm).step_by(3) {
            let (a, b) = (i64::from(a), i64::from(b));
            ab += a * b;
            aa += a * a;
            bb += b * b;
        }
        if ab > 0 && (ab as f64).powi(2) > 0.38 * aa as f64 * bb as f64 {
            return true;
        }
    }
    false
}

/// Усиление звука для детектора поверх «Усиления микрофона для ИИ» (`mic_gain` — во сколько раз голос хозяина тише нужного).
pub(super) fn detector_gain(mic_gain: Option<f32>) -> f32 {
    mic_gain.map_or(1.0, |gain| gain.clamp(1.0, crate::cloud_voice::GEMINI_GAIN_OVER_REPLY))
}

/// Сколько собственного голоса колонка слышит сквозь эхоподавление. Уровни здесь приведены к условиям замера:
/// громкость 75 %, усиление микрофона 12 дБ. На других колонках и настройках они растут и падают вместе со `scale`.
#[derive(Default)]
pub(super) struct OwnVoice {
    learned: f64,
    stopped: Option<(Instant, f64)>,
}

impl OwnVoice {
    /// Обрывки ответа на Миди доходят до 160, голос хозяина через комнату — 160–1300.
    const SURE: f64 = 220.0;
    const VOLUME: f64 = 7.5;
    const MIC_DB: i64 = 12;
    const TOP: f64 = 900.0;
    /// Тише этого обрывка не прерывает ответ и детектор речи: он мог услышать кашель или разговор в другой комнате.
    const FAINT: f64 = 60.0;
    /// Порог 0.11.8 до усиления: без детектора речи колонка не чувствительнее, чем была.
    const BEFORE: f64 = 115.0;
    /// Детектор речи находит человека не позже чем через 1,2 с, расшифровка приходит ещё позже.
    const VAD_WAIT: Duration = Duration::from_millis(1500);
    const WORDS_WAIT: Duration = Duration::from_millis(2500);

    /// Во сколько раз обрывки сильнее замеренных при этом усилении микрофона и громкости.
    /// Без детектора речи громкость порог не поднимает, иначе громкий ответ будет не перебить.
    pub(super) fn scale(mic_db: i64, volume: f64, vad: bool) -> f64 {
        let volume = if vad { volume } else { volume.min(Self::VOLUME) };
        let db = (mic_db - Self::MIC_DB) as f64 + crate::speakervol::voice_louder_db(volume, Self::VOLUME);
        10f64.powf(db / 20.0)
    }

    /// Порог, которому колонка научилась раньше (хранит `own_voice::Guard`).
    pub(super) fn remember(&mut self, learned: f64) { self.learned = learned; }

    /// С какого уровня до усиления звук прерывает ответ. `boosted`: детектор слушает усиленный звук, и обрывки усилены
    /// вместе с голосом; `human`: детектор речи слышит человека.
    pub(super) fn gate(&self, scale: f64, boosted: bool, human: bool) -> f64 {
        match (boosted, human) {
            (true, true) => Self::FAINT * scale,
            (true, false) => (self.learned.max(Self::SURE) * scale).max(Self::BEFORE),
            (false, true) => 0.0,
            (false, false) => self.learned * scale,
        }
    }

    /// Во сколько раз ослабить обрывок для модели, чтобы на любой колонке он был не громче, чем при замере.
    pub(super) fn hush(&self, scale: f64) -> f32 {
        (Self::SURE / (self.learned.max(Self::SURE) * scale)).min(1.0) as f32
    }

    /// Ответ прерван, а детектор речи молчит. Человек это был или мы сами, покажут следующие секунды.
    pub(super) fn stopped(&mut self, now: Instant, level: f64) { self.stopped = Some((now, level)); }

    pub(super) fn forget(&mut self) { self.stopped = None; }

    pub(super) fn waiting(&self) -> bool { self.stopped.is_some() }

    /// Детектор речи промолчал и слов не было — ответ прервал наш же голос. Запоминаем его уровень, и такой звук
    /// больше не прерывает. `words`: сколько прошло с последних слов человека. Возвращает новый порог.
    pub(super) fn learn(&mut self, now: Instant, human: bool, words: Duration) -> Option<f64> {
        let (at, level) = self.stopped?;
        let passed = now.saturating_duration_since(at);
        if (human && passed < Self::VAD_WAIT) || words <= passed {
            self.stopped = None;
        } else if passed >= Self::WORDS_WAIT {
            self.stopped = None;
            let level = (level * 1.5).min(Self::TOP);
            if level > self.learned {
                self.learned = level;
                return Some(level);
            }
        }
        None
    }
}

/// Кто звучит поверх ответа: человек или сама колонка. Станция Макс присылает рядом с очищенным микрофоном
/// сырой. Свой звук прошивка вычитает, а голос человека усиливает, поэтому уровни каналов их различают.
/// Замер 29.12.2026, сырой к очищенному: ответ колонки 2,2–14, люди в комнате 0,4–1,3.
#[derive(Default)]
pub(super) struct NearVoice {
    /// Остаток пачки короче кадра.
    rest: Vec<i16>,
    /// Прошивка вычитает не всегда: сверяем с тем, что колонка играет на самом деле.
    own: OwnSound,
    /// Сколько очищенного звука пришло без общей пачки дорожек.
    missed: usize,
    /// Уровни сырого канала: очищенный приходит на 100 мс позже него.
    before: VecDeque<f64>,
    heard: VecDeque<(Sound, f64)>,
    /// Реплика уже прервала ответ, и сколько кадров назад в ней был последний громкий звук.
    said: Option<usize>,
    /// Человек говорит с колонкой: сколько кадров назад он звучал. Начатую фразу отдаём целиком.
    phrase: Option<usize>,
    floor: f64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sound {
    Quiet,
    /// Прошивка вычла почти всё: это сама колонка.
    Own,
    /// Звук из комнаты без голосовых импульсов: согласный, стук, хлопок.
    Room,
    Voice,
}

impl NearVoice {
    const FRAME: usize = RATE / 50;
    /// Дорожки в пачке прослойки: очищенная, сырая, свой звук.
    pub(super) const LANES: usize = 3;
    /// С запасом на разнобой пачек микрофона (64 мс).
    const BEFORE: usize = 9;
    /// Сколько последних кадров решают, чей это звук, и на скольких ищем обращение к нам.
    const NOW: usize = 6;
    const PHRASE: usize = 12;
    /// Пауза между репликами, 0,4 с: до неё та же реплика второй раз не прерывает.
    const PAUSE: usize = 20;
    /// Дольше этого, 0,6 с, внутри фразы не молчат.
    const BREATH: usize = 30;
    const RATIO: f64 = 1.7;
    const QUIET: f64 = 60.0;

    /// `lanes` — общая пачка прослойки, `passed` — сколько за это время пришло очищенного звука.
    pub(super) fn hear(&mut self, lanes: &[i16], passed: usize) {
        if lanes.is_empty() {
            // Прослойка замолчала: сравнивать нечего.
            self.missed += passed;
            if self.missed > RATE / 4 { *self = Self::default(); }
            return;
        }
        self.missed = 0;
        self.rest.extend_from_slice(lanes);
        let ready = self.rest.len() / (Self::FRAME * Self::LANES);
        for i in 0..ready {
            let pack = &self.rest[i * Self::FRAME * Self::LANES..][..Self::FRAME * Self::LANES];
            let lane = |n: usize| pack.iter().skip(n).step_by(Self::LANES).copied().collect::<Vec<i16>>();
            let (frame, raw, own) = (lane(0), lane(1), lane(2));
            crate::music_meter::push_live_16k(&own);
            let frame = &frame[..];
            if self.before.len() > Self::BEFORE { self.before.pop_front(); }
            self.before.push_back(rms(&raw));
            let level = rms(frame);
            let loudest = self.before.iter().copied().fold(0.0, f64::max);
            let cancelled = level < Self::QUIET || level * Self::RATIO <= loudest;
            self.own.hear(frame, &raw, &own, cancelled);
            let sound = if level < Self::QUIET {
                Sound::Quiet
            } else if cancelled || self.own.ours() {
                Sound::Own
            } else if voiced(frame) {
                Sound::Voice
            } else {
                Sound::Room
            };
            let person = matches!(sound, Sound::Voice | Sound::Room);
            let loud = person && level >= self.floor;
            self.phrase = self.phrase.map(|ago| if person { 0 } else { ago + 1 }).filter(|ago| *ago < Self::BREATH);
            self.said = self.said.map(|ago| if loud { 0 } else { ago + 1 }).filter(|ago| *ago < Self::PAUSE);
            if self.heard.len() >= Self::PHRASE { self.heard.pop_front(); }
            self.heard.push_back((sound, level));
        }
        self.rest.drain(..ready * Self::FRAME * Self::LANES);
    }

    /// Сколько отсчётов во всех дорожках пачки приходится на это время.
    pub(super) fn samples(time: Duration) -> usize {
        time.as_millis() as usize * (RATE / 1000) * Self::LANES
    }

    /// Обе дорожки идут, и по ним можно судить, чей это звук.
    pub(super) fn both(&self) -> bool {
        !self.heard.is_empty()
    }

    /// Человек говорит с колонкой прямо сейчас.
    pub(super) fn speaking(&self) -> bool {
        self.phrase.is_some()
    }

    /// С какой громкости голос поверх ответа обращён к колонке. `called` — как громко её позвали.
    /// Разговор людей в комнате заметно тише: замер 29.12.2026, имя 325, «стоп» до 465, разговор до 255.
    fn floor(called: f64) -> f64 {
        (called * 0.7).min(300.0)
    }

    fn now(&self) -> impl Iterator<Item = &(Sound, f64)> {
        self.heard.iter().rev().take(Self::NOW)
    }

    /// Звук поверх ответа не для нас: это сама колонка или голос тише, чем тот, что её позвал.
    pub(super) fn ignores(&mut self, called: f64) -> bool {
        let floor = Self::floor(called);
        if self.verdict() == Some(true) && self.now().any(|(sound, level)| *sound == Sound::Voice && *level >= floor) {
            self.phrase = Some(0);
        }
        self.both() && self.phrase.is_none() && (self.verdict() == Some(false) || self.now().all(|(_, level)| *level < floor))
    }

    /// Человек обращается к колонке поверх её ответа. Стук громче голоса, но голосовых импульсов в нём нет,
    /// а в коротком «стоп» их один-два кадра.
    pub(super) fn interrupts(&mut self, called: f64) -> bool {
        let floor = Self::floor(called);
        self.floor = floor;
        let loud = |wanted: &[Sound]| self.heard.iter().filter(|(sound, level)| *level >= floor && wanted.contains(sound)).count();
        let hit = self.said.is_none() && loud(&[Sound::Voice, Sound::Room]) >= 3 && loud(&[Sound::Voice]) >= 1;
        if hit { self.said = Some(0); }
        hit
    }

    /// `Some(true)` — человек, `Some(false)` — сама колонка, `None` — тихо или непонятно.
    pub(super) fn verdict(&self) -> Option<bool> {
        let count = |wanted: Sound| self.now().filter(|(sound, _)| *sound == wanted).count();
        let (voice, room, own) = (count(Sound::Voice), count(Sound::Room), count(Sound::Own));
        if voice >= 1 && voice + room >= 3 && voice + room > own { Some(true) }
        else if own >= 1 && own >= voice + room { Some(false) }
        else { None }
    }
}

/// Детектор встречной речи (double-talk) на очищенном после AEC3+NS сигнале.
/// Не режет поток во время пауз и работает только для мгновенного сброса хвоста ответа при перебивании.
pub(super) struct DoubleTalkDetector {
    recent: Vec<i16>,
    frames: VecDeque<(usize, bool, bool)>,
    loudest: f64,
    samples: usize,
    floor: f64,
    triggered: bool,
    frames_seen: u32,
    triggers: u32,
    echo_vetos: u32,
    spectral_vetos: u32,
    in_rms_sum: f64,
    out_rms_sum: f64,
    out_rms_peak: f64,
    erle_sum: f64,
    last_delay_ms: i32,
    recent_in_rms: f64,
    recent_out_rms: f64,
    firmware_clean: u32,
}

impl Default for DoubleTalkDetector {
    fn default() -> Self {
        Self {
            recent: Vec::new(),
            frames: VecDeque::new(),
            loudest: 0.0,
            samples: 0,
            floor: 35.0,
            triggered: false,
            frames_seen: 0,
            triggers: 0,
            echo_vetos: 0,
            spectral_vetos: 0,
            in_rms_sum: 0.0,
            out_rms_sum: 0.0,
            out_rms_peak: 0.0,
            erle_sum: 0.0,
            last_delay_ms: 0,
            recent_in_rms: 0.0,
            recent_out_rms: 0.0,
            firmware_clean: 0,
        }
    }
}

impl DoubleTalkDetector {
    pub(super) const KEEP: usize = RATE * 240 / 1000;

    #[cfg(test)]
    pub(super) fn is_triggered(&self) -> bool {
        self.triggered
    }

    #[cfg(test)]
    pub(super) fn floor(&self) -> f64 {
        self.floor
    }

    fn track_in_rms(&mut self, stats: CaptureStats) {
        self.firmware_clean += u32::from(stats.firmware_clean);
        if stats.echo_active {
            let cur = f64::from(stats.in_rms);
            self.recent_in_rms = if cur >= self.recent_in_rms {
                cur
            } else {
                self.recent_in_rms * 0.90
            };
            let cur_out = f64::from(stats.out_rms);
            self.recent_out_rms = if cur_out >= self.recent_out_rms {
                cur_out
            } else {
                self.recent_out_rms * 0.85
            };
        } else {
            self.recent_in_rms *= 0.70;
            self.recent_out_rms *= 0.70;
        }
    }

    /// Прогрев оценки эха в первые 550 мс ответа (без срабатывания перебивания).
    pub(super) fn warm(&mut self, clean: &[i16], stats: CaptureStats) {
        if clean.is_empty() {
            return;
        }
        let level = rms(clean);
        self.track_in_rms(stats);
        self.frames_seen += 1;
        self.in_rms_sum += f64::from(stats.in_rms);
        self.out_rms_sum += f64::from(stats.out_rms);
        self.erle_sum += f64::from(stats.erle_db);
        self.last_delay_ms = stats.delay_ms;
        self.out_rms_peak = self.out_rms_peak.max(f64::from(stats.out_rms));
        let target = level.min(180.0);
        if target > self.floor {
            self.floor += (target - self.floor) * 0.12;
        }
    }

    /// AEC3 почти не гасит эхо (ERLE < 6 дБ) и при этом после VQE в микрофон летит громкий остаток ответа.
    pub(super) fn echo_leaking(&self, stats: CaptureStats) -> bool {
        stats.echo_active
            && (!stats.erle_db.is_finite() || stats.erle_db < 6.0)
            && ((self.recent_out_rms > 65.0 && self.recent_in_rms > 80.0)
                || f64::from(stats.in_rms) > 250.0
                || (f64::from(stats.out_rms) > 65.0 && f64::from(stats.in_rms) > 80.0))
    }

    /// Остаточный сигнал после AEC3 объясняется эхом громкого фрагмента ответа и хвостом комнаты.
    pub(super) fn residual_echo_frame(&self, stats: CaptureStats, human: bool) -> bool {
        if !stats.echo_active {
            return false;
        }
        let effective_in = f64::from(stats.in_rms).max(self.recent_in_rms * 0.65);
        if effective_in < 150.0 {
            return false;
        }
        let max_ratio = if human { 0.18 } else { 0.24 };
        f64::from(stats.out_rms) <= effective_in * max_ratio
    }

    pub(super) fn is_residual_echo(&self, stats: CaptureStats) -> bool {
        self.residual_echo_frame(stats, false)
    }

    /// Возвращает `true` один раз на фронте подтверждённой речи пользователя поверх ответа колонки.
    #[cfg(test)]
    pub(super) fn observe(&mut self, clean: &[i16], human: bool, stats: CaptureStats) -> bool {
        self.observe_over(clean, 0.0, human, stats)
    }

    /// Самый громкий звук фразы, которая прервала ответ.
    pub(super) fn loudest(&self) -> f64 { self.loudest }

    /// То же, но звук тише `gate` ответ не прерывает: это может быть наш же голос.
    pub(super) fn observe_over(&mut self, clean: &[i16], gate: f64, human: bool, stats: CaptureStats) -> bool {
        if clean.is_empty() {
            return false;
        }
        self.track_in_rms(stats);
        self.frames_seen += 1;
        self.in_rms_sum += f64::from(stats.in_rms);
        self.out_rms_sum += f64::from(stats.out_rms);
        self.erle_sum += f64::from(stats.erle_db);
        self.last_delay_ms = stats.delay_ms;

        if self.triggered {
            return false;
        }
        self.out_rms_peak = self.out_rms_peak.max(f64::from(stats.out_rms));
        let residual_echo = self.residual_echo_frame(stats, human);

        for chunk in clean.chunks(RATE / 100) {
            let n = chunk.len();
            let expired = (self.recent.len() + n).saturating_sub(RATE / 50);
            self.recent.drain(..expired);
            self.recent.extend_from_slice(chunk);

            let level = rms(chunk);
            let mut threshold = if human {
                (self.floor * 2.5).max(75.0)
            } else {
                (self.floor * 3.2).max(115.0)
            };
            if stats.echo_active && !stats.converged {
                threshold = threshold.max(240.0);
            } else if self.echo_leaking(stats) {
                threshold = threshold.max(if human { 165.0 } else { 190.0 });
            }
            let active = !residual_echo && level > threshold.max(gate);
            let pulse = active && voiced(&self.recent);
            if active {
                self.loudest = level.max(self.loudest * 0.9);
            } else {
                self.loudest *= 0.9;
            }

            // Пол поднимается только от ровного остаточного фона, но не от голоса пользователя.
            if !pulse && level < self.floor * 2.5 {
                let change = (level - self.floor).clamp(-self.floor, self.floor.max(12.0));
                self.floor += change * if change < 0.0 { 0.12 } else { 0.04 };
            }

            self.frames.push_back((n, active, pulse));
            self.samples += n;
            while self.samples > Self::KEEP {
                self.samples -= self.frames.pop_front().unwrap().0;
            }
        }

        let (mut sound, mut voice) = (0usize, 0usize);
        for &(n, active, pulse) in &self.frames {
            if active {
                sound += n;
            }
            if pulse {
                voice += n;
            }
        }
        let ms = RATE / 1000;
        let clean_rms = rms(clean);
        let strong_unvoiced = (!stats.echo_active || (stats.converged && stats.erle_db >= 10.0))
            && sound >= 100 * ms
            && clean_rms >= (self.floor * 7.0).max(450.0);
        let confirmed = !residual_echo
            && if human {
                (voice >= 40 * ms && sound >= 60 * ms)
                    || (voice >= 30 * ms && sound >= 80 * ms)
                    || strong_unvoiced
            } else {
                (voice >= 60 * ms && sound >= 80 * ms)
                    || (sound >= 100 * ms && clean_rms >= (self.floor * 4.5).max(260.0))
            };
        if confirmed {
            self.triggered = true;
            self.triggers += 1;
            return true;
        }
        false
    }

    pub(super) fn reject_coherent_echo(&mut self, spectral: bool) -> u32 {
        self.triggered = false;
        self.triggers = self.triggers.saturating_sub(1);
        self.frames.clear();
        self.recent.clear();
        self.samples = 0;
        self.echo_vetos = self.echo_vetos.saturating_add(1);
        if spectral {
            self.spectral_vetos = self.spectral_vetos.saturating_add(1);
        }
        self.echo_vetos
    }

    pub(super) fn reset(&mut self) -> Option<EchoSummary> {
        let summary = (self.frames_seen >= 100).then(|| {
            let n = f64::from(self.frames_seen);
            EchoSummary {
                avg_erle_db: self.erle_sum / n,
                avg_in_rms: self.in_rms_sum / n,
                avg_out_rms: self.out_rms_sum / n,
                peak_out_rms: self.out_rms_peak,
                delay_ms: self.last_delay_ms,
                triggers: self.triggers,
                echo_vetos: self.echo_vetos,
                spectral_vetos: self.spectral_vetos,
                firmware_clean: f64::from(self.firmware_clean) / n,
            }
        });
        self.frames.clear();
        self.recent.clear();
        self.samples = 0;
        self.triggered = false;
        self.frames_seen = 0;
        self.triggers = 0;
        self.echo_vetos = 0;
        self.spectral_vetos = 0;
        self.in_rms_sum = 0.0;
        self.out_rms_sum = 0.0;
        self.out_rms_peak = 0.0;
        self.erle_sum = 0.0;
        self.last_delay_ms = 0;
        self.recent_in_rms = 0.0;
        self.recent_out_rms = 0.0;
        self.firmware_clean = 0;
        self.floor = self.floor.clamp(15.0, 90.0);
        summary
    }
}

/// Звук, вместо которого модель получила тишину: колонка ещё не решила, человек это или её эхо.
/// Голос подтвердился — отдаём его следом, чтобы у короткой команды не пропало начало.
#[derive(Default)]
pub(super) struct Withheld(VecDeque<i16>);

impl Withheld {
    pub(super) const KEEP: usize = RATE * 320 / 1000;

    pub(super) fn push(&mut self, pcm: &[i16]) {
        let pcm = &pcm[pcm.len().saturating_sub(Self::KEEP)..];
        let extra = (self.0.len() + pcm.len()).saturating_sub(Self::KEEP);
        self.0.drain(..extra);
        self.0.extend(pcm);
    }

    pub(super) fn clear(&mut self) { self.0.clear(); }

    /// Начало фразы, пока решали, человек ли это: 0,16 с. Человек молчит — придержан был наш же звук.
    pub(super) fn start(&mut self, near: Option<&NearVoice>) -> Vec<i16> {
        let mut held = self.take();
        if !near.is_some_and(NearVoice::speaking) { return Vec::new(); }
        held.drain(..held.len().saturating_sub(RATE * 160 / 1000));
        held
    }

    pub(super) fn take(&mut self) -> Vec<i16> { std::mem::take(&mut self.0).into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Уровни сняты со Станции Макс: 20 мс очищенного и сырого микрофона, `true` — в кадре слышен голос.
    fn near(frames: impl IntoIterator<Item = (f64, f64, bool)>) -> NearVoice {
        let mut near = NearVoice::default();
        listen(&mut near, frames, |_| {});
        near
    }

    fn listen(near: &mut NearVoice, frames: impl IntoIterator<Item = (f64, f64, bool)>, mut each: impl FnMut(&mut NearVoice)) {
        let mut seed = 1u32;
        for (n, (clean, raw, voice)) in frames.into_iter().enumerate() {
            // Голос: основной тон 150 Гц с обертонами, у стука и согласных голосовых импульсов нет.
            let wave: Vec<f64> = (0..NearVoice::FRAME).map(|i| if voice {
                let t = (n * NearVoice::FRAME + i) as f64 * 150.0 * std::f64::consts::TAU / RATE as f64;
                (1..=6).map(|k| (t * k as f64).cos() / k as f64).sum::<f64>() / 0.8635
            } else {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (f64::from(seed >> 16) / 32_768.0 - 1.0) * 1.732
            }).collect();
            let pack: Vec<i16> = wave.iter().flat_map(|v| [(v * clean) as i16, (v * raw) as i16, 0]).collect();
            near.hear(&pack, NearVoice::FRAME);
            each(near);
        }
    }

    fn said(levels: &[f64], echo: f64) -> Vec<(f64, f64, bool)> {
        levels.iter().map(|&clean| (clean, echo.max(clean * 0.4), true)).collect()
    }

    #[test]
    fn two_microphone_lanes_tell_a_person_from_the_speaker_itself() {
        let quiet = [(8.0, 17.0, false); 10];
        assert_eq!(near(quiet).verdict(), None);
        // Рассказ Макса: сырой 1340, очищенный с усилением до 450.
        let story = [(320.0, 1340.0, true), (180.0, 893.0, true), (450.0, 976.0, true), (60.0, 761.0, true)];
        assert_eq!(near(quiet.into_iter().chain(story)).verdict(), Some(false));
        // Человек в комнате: каналы расходятся на 100 мс.
        let person = [(9.0, 120.0, true), (9.0, 200.0, true), (9.0, 182.0, true), (9.0, 150.0, true), (9.0, 140.0, true),
            (240.0, 130.0, true), (446.0, 120.0, true), (380.0, 110.0, true), (300.0, 90.0, true)];
        assert_eq!(near(quiet.into_iter().chain(person)).verdict(), Some(true));
        // Человек говорит поверх тихого ответа.
        let over = said(&[520.0, 480.0, 610.0, 430.0], 320.0);
        assert_eq!(near(story.into_iter().chain([(9.0, 40.0, true); 12]).chain(over)).verdict(), Some(true));
    }

    /// Запись 29.12.2026, громкость 80%, эхо до 440: «стоп» поверх рассказа, один голосовой кадр и три глухих.
    #[test]
    fn a_short_stop_over_a_loud_reply_interrupts_it() {
        let stop = [(34.0, 444.0, true), (62.0, 216.0, true), (109.0, 169.0, true), (358.0, 184.0, true),
            (415.0, 227.0, false), (363.0, 317.0, false), (267.0, 311.0, false), (171.0, 417.0, true)];
        let mut heard = near(stop);
        assert!(heard.interrupts(274.0));
        assert!(!heard.interrupts(274.0), "одно «стоп» прерывает один раз");
    }

    /// 29.12.2026: разбор отстал на 2 с. Дорожки брали самые свежие, там уже тишина, и вопрос «Почему небо
    /// голубое?» считался разговором не с нами.
    #[test]
    fn a_question_is_heard_when_the_work_is_two_seconds_late() {
        let chunk = NearVoice::FRAME / 2;
        let loud = |ms: usize| (200..1200).contains(&ms);
        let lanes: Vec<i16> = (0..3200 * RATE / 1000).flat_map(|i| {
            let t = i as f64 * 150.0 * std::f64::consts::TAU / RATE as f64;
            let v = (1..=6).map(|k| (t * k as f64).cos() / k as f64).sum::<f64>() / 0.8635;
            let (clean, raw) = if loud(i * 1000 / RATE) { (600.0, 240.0) } else { (9.0, 30.0) };
            [(v * clean) as i16, (v * raw) as i16, 0]
        }).collect();
        // Сколько кадров вопроса прошло к модели. `aligned` — дорожки берут за то же время, что и звук.
        let passed = |aligned: bool| {
            let raw = crate::audio::RawMicBuf::new(RATE * 4 * NearVoice::LANES);
            let (mut near, mut cursor, mut arrived, mut passed) = (NearVoice::default(), 0, 0, 0);
            for ms in (0..3200).step_by(10) {
                // Отставание 2 с: к разбору этого кадра на две секунды больше уже пришло.
                let come = lanes.len().min((ms + 10 + 2000) * RATE / 1000 * NearVoice::LANES);
                raw.push(&lanes[arrived..come]);
                let behind = come / NearVoice::LANES * 1000 / RATE - (ms + 10);
                arrived = come;
                let mut fresh = Vec::new();
                raw.take_older(&mut cursor, &mut fresh, if aligned { NearVoice::samples(Duration::from_millis(behind as u64)) } else { 0 });
                near.hear(&fresh, chunk);
                passed += usize::from(loud(ms) && !near.ignores(325.0));
            }
            passed
        };
        assert!(passed(true) >= 90, "вопрос прошёл не весь: {} из 100", passed(true));
        assert!(passed(false) < 30, "проверка не ловит саму ошибку: {}", passed(false));
    }

    /// 29.12.2026: Паша говорил поверх музыки, и одна фраза прервала ответ пятнадцать раз за секунду.
    #[test]
    fn a_long_phrase_interrupts_once() {
        let mut heard = near([(9.0, 30.0, true); 4]);
        let mut phrase = |pause: usize| {
            let mut hits = 0;
            let frames = [(900.0, 300.0, true); 40].into_iter().chain(vec![(9.0, 30.0, true); pause]);
            listen(&mut heard, frames, |near| hits += usize::from(near.interrupts(274.0)));
            hits
        };
        assert_eq!(phrase(5), 1);
        assert_eq!(phrase(25), 0, "пауза внутри фразы");
        assert_eq!(phrase(25), 1, "новая фраза прерывает снова");
    }

    /// Та же запись: стук рядом с колонкой впятеро громче голоса, ответ из-за него обрывался.
    #[test]
    fn a_knock_does_not_interrupt() {
        let knock = [(33.0, 254.0, true), (1651.0, 293.0, false), (1682.0, 300.0, false), (858.0, 295.0, false), (521.0, 329.0, false), (371.0, 195.0, false)];
        assert!(!near(knock).interrupts(274.0));
    }

    /// Люди переговариваются в комнате, пока Макс рассказывает: рассказ обрывался.
    #[test]
    fn talk_in_the_room_is_quieter_than_the_one_who_called() {
        let called = 325.0;
        let room = [54.0, 59.0, 40.0, 75.0, 102.0, 181.0, 255.0, 238.0, 153.0, 120.0, 84.0, 104.0];
        let mut talk = near(said(&room, 30.0));
        assert_eq!(talk.verdict(), Some(true), "это человек");
        assert!(!talk.interrupts(called), "но говорит не с колонкой");
        assert!(near(said(&room[..6], 30.0)).ignores(called), "и нейросети его не отдаём");
        // Позвали шёпотом: дальше тоже слушаем шёпот. Позвали в упор: с двух метров всё равно слышно.
        assert!(near(said(&room, 30.0)).interrupts(90.0));
        assert!(near(said(&[129.0, 225.0, 239.0, 442.0, 465.0, 351.0], 120.0)).interrupts(4000.0));
        // Себя колонка не слушает при любой громкости.
        let mut own = near([(600.0, 2400.0, true); 6]);
        assert!(own.ignores(called) && !own.interrupts(called));
        // Позвали кнопкой: сравнить не с чем, решает только то, чей это голос.
        assert!(near(said(&room, 30.0)).interrupts(0.0));
    }

    /// 29.12.2026: под музыку из фразы «включи режим диджея» вырезались тихие слоги, и нейросеть слышала другое.
    #[test]
    fn a_phrase_over_music_is_heard_whole() {
        let music = [(15.0, 130.0, true); 20];
        let words = [(420.0, 180.0, true), (310.0, 150.0, true), (90.0, 130.0, true), (70.0, 130.0, false), (30.0, 130.0, true), (25.0, 130.0, true)];
        let mut heard = near(music);
        assert!(heard.ignores(274.0) && near([(70.0, 400.0, true); 20]).ignores(0.0), "саму музыку не отдаём");
        let mut lost = Vec::new();
        let frames = words.into_iter().flat_map(|word| [word; 5]).cycle().take(120);
        listen(&mut heard, frames, |near| lost.push(near.ignores(274.0)));
        assert!(!lost.contains(&true), "{lost:?}");
        // Договорил: через 0,6 с снова только музыка.
        let mut after = Vec::new();
        listen(&mut heard, [(15.0, 130.0, true); 40], |near| after.push(near.ignores(274.0)));
        assert!(!after[10] && after[39]);
        // Ответа нет, играет только музыка: тихую фразу тоже слушаем.
        assert!(!near(music.into_iter().chain([(150.0, 100.0, true); 6])).ignores(0.0));
    }

    #[test]
    fn a_silent_shim_never_accuses_anyone() {
        let mut near = near([(300.0, 900.0, true); 10]);
        assert_eq!(near.verdict(), Some(false));
        for _ in 0..3 { near.hear(&[], 1024); }
        assert!(near.both(), "пачка опоздала, а не пропала");
        for _ in 0..3 { near.hear(&[], 1024); }
        assert_eq!(near.verdict(), None);
        assert!(!near.both() && !near.ignores(300.0), "дорожек нет: решает прежний детектор");
        // Пачки любой длины складываются в кадры.
        for n in [1, 100, 7, 960, 3, 480, 960, 960] { near.hear(&vec![0; n], 320); }
        assert_eq!(near.heard.len(), 3);
    }

    /// 29.12.2026: прошивка на секунду перестала вычитать, и рассказ Макса оборвал сам себя.
    #[test]
    fn a_failed_echo_canceller_does_not_turn_our_voice_into_a_person() {
        // Свой звук приходит в сырую дорожку с ослаблением 0,05, в очищенную через 98 мс без вычитания.
        use crate::own_sound::tests::{PERSON, STATION, voice};
        let seconds = 6;
        let own: Vec<f64> = (0..RATE * seconds).map(|i| f64::from(voice(i, STATION, 6000.0))).collect();
        let person: Vec<f64> = (0..RATE * seconds).map(|i| f64::from(voice(i + 5000, PERSON, 400.0))).collect();
        let play = |cancelled: bool, talks: std::ops::Range<usize>, loud: f64| {
            let mut near = NearVoice::default();
            let (mut hits, mut person_frames) = (0, 0);
            for frame in 0..RATE * seconds / NearVoice::FRAME {
                let pack: Vec<i16> = (frame * NearVoice::FRAME..(frame + 1) * NearVoice::FRAME).flat_map(|i| {
                    let said = |i: usize| if talks.contains(&i) { person[i] * loud } else { 0.0 };
                    let raw = |i: usize| own[i] * 0.05 + said(i);
                    let late = i.checked_sub(1571).map_or(0.0, |i| (if cancelled { said(i) } else { raw(i) }) * 2.4);
                    [late as i16, raw(i) as i16, own[i] as i16]
                }).collect();
                near.hear(&pack, NearVoice::FRAME);
                hits += usize::from(near.interrupts(60.0));
                person_frames += usize::from(near.verdict() == Some(true));
            }
            (hits, person_frames)
        };
        assert_eq!(play(false, 0..0, 1.0).0, 0, "сами себя не перебиваем");
        assert!(play(false, 0..0, 1.0).1 < 5);
        let (hits, frames) = play(true, RATE * 3..RATE * 5, 1.0);
        assert!(hits >= 1 && frames > 40, "человека поверх ответа слышим: {hits}, {frames}");
        assert!(play(false, RATE * 3..RATE * 5, 3.0).0 >= 1, "пока прошивка сбоит, слышим того, кто громче колонки");
    }

    /// 29.12.2026: колонка приняла своё «Да?» за вопрос и ответила «Чего „да“?».
    #[test]
    fn our_own_tail_is_not_the_start_of_a_phrase() {
        let cue = [(12.0, 158.0, true), (49.0, 333.0, true), (90.0, 333.0, true), (80.0, 300.0, true), (70.0, 200.0, true), (62.0, 190.0, true)];
        let mut heard = near(cue);
        let mut held = Withheld::default();
        assert!(heard.ignores(0.0));
        held.push(&[7; 4000]);
        // Отклик кончился, человек молчит.
        listen(&mut heard, [(12.0, 22.0, true); 10], |_| {});
        assert!(!heard.ignores(0.0) && held.start(Some(&heard)).is_empty(), "хвост отклика не отдаём");
        // Человек заговорил: возвращаем только само начало.
        let mut heard = near(cue);
        held.push(&[7; 4000]);
        listen(&mut heard, [(280.0, 120.0, true); 6], |near| { near.ignores(0.0); });
        assert_eq!(held.start(Some(&heard)).len(), 2560);
        assert!(held.start(Some(&heard)).is_empty(), "один раз");
        held.push(&[7; 4000]);
        assert!(held.start(None).is_empty(), "на других колонках всё по-прежнему");
    }

    #[test]
    fn withheld_speech_keeps_the_latest_samples_once() {
        let mut held = Withheld::default();
        assert!(held.take().is_empty());
        held.push(&[1; 160]);
        held.push(&[2; 160]);
        assert_eq!(held.take(), [[1; 160], [2; 160]].concat());
        assert!(held.take().is_empty(), "второй раз тот же звук не отдаём");
        for level in 0..100 { held.push(&[level; 160]); }
        let pcm = held.take();
        assert_eq!(pcm.len(), Withheld::KEEP);
        assert_eq!((pcm[0], *pcm.last().unwrap()), (100 - (Withheld::KEEP / 160) as i16, 99));
        held.push(&vec![7; Withheld::KEEP * 2]);
        assert_eq!(held.take().len(), Withheld::KEEP);
        held.push(&[1; 160]);
        held.clear();
        assert!(held.take().is_empty());
    }

    fn speech(i: usize, amp: f32) -> i16 {
        let t = i as f32 * std::f32::consts::TAU * 135. / RATE as f32;
        (amp * (0.50 * t.sin() + 0.34 * (2. * t).sin() + 0.23 * (3. * t).sin())) as i16
    }

    fn converged_stats(in_rms: f32, out_rms: f32) -> CaptureStats {
        CaptureStats {
            in_rms,
            out_rms,
            render_rms: 900.0,
            erle_db: 22.0,
            delay_ms: 40,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        }
    }

    #[test]
    fn quiet_human_speech_and_short_stop_trigger_double_talk_fast() {
        for (frame, human, amp) in [(160, true, 320.0), (160, false, 480.0)] {
            let mut det = DoubleTalkDetector::default();
            let mut triggered_ms = None;
            let frames = RATE / 4 / frame;
            for i in 0..frames {
                let pcm: Vec<i16> = (i * frame..(i + 1) * frame).map(|k| speech(k, amp)).collect();
                let stats = converged_stats(600.0, rms(&pcm) as f32);
                if det.observe(&pcm, human, stats) {
                    triggered_ms = Some((i + 1) * frame * 1000 / RATE);
                    assert!(!det.observe(&pcm, human, stats));
                    break;
                }
            }
            let elapsed = triggered_ms.expect("speech should trigger double-talk");
            assert!(elapsed <= 120, "frame={frame} human={human} took {elapsed}ms");
        }
    }

    #[test]
    fn quiet_near_end_speech_crosses_the_threshold_with_capped_mic_gain() {
        let mut raw = DoubleTalkDetector::default();
        let mut gained = DoubleTalkDetector::default();
        for i in 0..80 {
            let frame: Vec<_> = (i * 160..(i + 1) * 160)
                .map(|n| speech(n, if i < 60 { 18. } else { 105. }))
                .collect();
            let stats = converged_stats(90., rms(&frame) as f32);
            assert!(!raw.observe(&frame, true, stats));
            if gained.observe(&super::super::boost(&frame, 12), true, stats) {
                assert!(i >= 60, "low residual echo triggered a stop");
                return;
            }
        }
        panic!("missed quiet speech");
    }

    #[test]
    fn distant_speech_needs_the_measured_gain_and_residual_echo_still_does_not_trigger() {
        let extra = crate::cloud_voice::GEMINI_GAIN_OVER_REPLY;
        let mut capped = DoubleTalkDetector::default();
        let mut measured = DoubleTalkDetector::default();
        let mut found = None;
        for i in 0..100 {
            // 0,6 с остатка эха, дальше голос издалека (RMS около 15).
            let frame: Vec<_> = (i * 160..(i + 1) * 160).map(|n| speech(n, if i < 60 { 8. } else { 32. })).collect();
            let stats = converged_stats(90., rms(&frame) as f32);
            let near = super::super::boost(&frame, 12);
            assert!(!capped.observe(&near, true, stats));
            if found.is_none() && measured.observe(&crate::cloud_voice::louder(&near, extra), true, stats) {
                found = Some(i);
            }
        }
        let at = found.expect("distant speech must stop the reply");
        assert!((60..75).contains(&at), "{at}");
    }

    #[test]
    fn scraps_of_our_own_voice_do_not_stop_the_reply() {
        // Прошивка Миди убирает эхо, но пропускает обрывки. Усиление для ИИ 10 дБ и тихий микрофон — ещё вдвое.
        let gain = 10f64.powf(0.5) * 2.0;
        let stats = |level| CaptureStats { firmware_clean: true, echo_active: false, ..converged_stats(level, level) };
        // Обрывок 120 мс каждые 0,8 с; на каком кадре ответ оборвётся.
        let stopped_at = |level: f32, human: bool, scale: f64| {
            let gate = OwnVoice::default().gate(scale, true, human);
            let mut det = DoubleTalkDetector::default();
            (0..400).find(|i| {
                let amp = if i % 80 < 12 { level / 0.45 } else { 15.0 };
                let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, amp)).collect();
                let raw = rms(&frame) as f32;
                det.observe_over(&crate::cloud_voice::louder(&frame, gain as f32), gate * gain, human, stats(raw))
            })
        };
        let stopped = |level, human| stopped_at(level, human, OwnVoice::scale(12, 7.5, true));
        for level in [62.0, 133.0, 160.0] {
            assert_eq!(stopped(level, false), None, "обрывок {level} оборвал ответ");
        }
        assert!(stopped(85.0, true).is_some_and(|i| i < 12), "тихий человек перебивает");
        assert_eq!(stopped(45.0, true), None, "детектор речи услышал шум, а это обрывок");
        assert!(stopped(400.0, false).is_some_and(|i| i < 12), "громкий голос перебивает и без детектора речи");

        // Полная громкость и микрофон +15 дБ: те же обрывки в три раза сильнее.
        let loud = OwnVoice::scale(15, 10.0, true);
        assert_eq!(stopped_at(160.0 * 3.1, false, loud), None);
        assert!(stopped_at(300.0, true, loud).is_some_and(|i| i < 12), "человека детектор речи слышит и на полной громкости");
    }

    #[test]
    fn own_voice_scale_follows_the_microphone_and_the_volume() {
        let scale = OwnVoice::scale;
        assert!((scale(12, 7.5, true) - 1.0).abs() < 0.001);
        assert!((scale(0, 7.5, true) - 0.251).abs() < 0.002, "без усиления микрофона тихий голос не теряем");
        assert!((scale(18, 7.5, true) - 1.995).abs() < 0.01);
        let by_volume: Vec<_> = (0..=10).map(|v| scale(12, f64::from(v), true)).collect();
        assert!(by_volume.windows(2).all(|p| p[0] < p[1]), "{by_volume:?}");
        assert!((2.0..2.5).contains(&by_volume[10]) && by_volume[4] < 0.36, "{by_volume:?}");
        assert_eq!(scale(12, 10.0, false), scale(12, 7.5, false), "без детектора речи выше не поднимаем");
        assert!(scale(12, 4.0, false) < 0.36);

        // Модель слышит обрывок не громче, чем при замере, на любой громкости и с любым микрофоном.
        let own = OwnVoice::default();
        for (mic, volume) in [(0, 3.0), (12, 7.5), (15, 10.0), (42, 10.0)] {
            let scale = scale(mic, volume, true);
            let heard = 160.0 * scale * f64::from(own.hush(scale));
            assert!(heard <= 160.5, "{mic} дБ, громкость {volume}: {heard}");
        }
        assert_eq!(own.hush(0.25), 1.0, "тихий звук не трогаем");
    }

    #[test]
    fn barge_in_is_never_more_sensitive_than_before_without_the_vad() {
        let mut own = OwnVoice::default();
        for learned in [0.0, 300.0] {
            own.remember(learned);
            for mic in [0, 6, 12, 24, 42] {
                for volume in 0..=10 {
                    for vad in [true, false] {
                        assert!(own.gate(OwnVoice::scale(mic, f64::from(volume), vad), true, false) >= 115.0, "{mic} дБ, {volume}");
                    }
                }
            }
        }
        // Человека слышит детектор речи: тихий голос прерывает, чем тише ответ, тем легче.
        assert!(own.gate(OwnVoice::scale(0, 5.0, true), true, true) < 10.0);
        assert_eq!(own.gate(OwnVoice::scale(12, 7.0, true), false, true), 0.0, "другие сервисы как раньше");
    }

    #[test]
    fn a_false_stop_teaches_the_speaker_its_own_voice() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let silent = Duration::MAX;
        // (через сколько мс детектор речи услышал человека, через сколько пришли слова)
        let after = |own: &mut OwnVoice, level: f64, human: Option<u64>, words: Option<u64>| {
            own.stopped(t0, level);
            (0..400u64).map(|i| i * 10).filter_map(|ms| {
                let said = words.filter(|w| ms >= *w).map_or(silent, |w| Duration::from_millis(ms - w));
                own.learn(at(ms), human.is_some_and(|h| ms >= h), said).map(|_| ms)
            }).next()
        };
        let mut own = OwnVoice::default();
        assert_eq!(own.gate(1.0, false, false), 0.0, "другим сервисам порог нужен, только если колонка ошиблась");
        assert_eq!(after(&mut own, 300.0, Some(1200), None), None, "человека услышал детектор речи");
        assert_eq!(after(&mut own, 300.0, None, Some(2000)), None, "пришли слова");
        assert_eq!(own.gate(1.0, false, false), 0.0);
        assert_eq!(after(&mut own, 300.0, Some(1900), None), Some(2500), "человек удивился уже после обрыва");
        assert_eq!((own.gate(1.0, false, false), own.gate(1.0, true, false)), (450.0, 450.0));
        assert_eq!(after(&mut own, 200.0, None, None), None, "тише известного");
        assert!(after(&mut own, 9000.0, None, None).is_some());
        assert_eq!(own.gate(1.0, false, false), OwnVoice::TOP, "человека всё равно можно услышать");

        let mut own = OwnVoice::default();
        own.stopped(t0, 300.0);
        own.forget();
        assert_eq!(own.learn(at(5000), false, silent), None, "разговор закончили раньше: вывода нет");

        // Тот же обрывок после урока ответ не прерывает, человек прерывает.
        let mut own = OwnVoice::default();
        let stats = |level| CaptureStats { firmware_clean: true, echo_active: false, ..converged_stats(level, level) };
        let run = |own: &OwnVoice, level: f64, human: bool| {
            let mut det = DoubleTalkDetector::default();
            (0..30).any(|i| {
                let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, (level / 0.45) as f32)).collect();
                det.observe_over(&frame, own.gate(1.0, false, human), human, stats(level as f32))
            }).then(|| det.loudest())
        };
        let level = run(&own, 200.0, false).expect("первый раз ошиблась");
        assert!((120.0..320.0).contains(&level), "{level}");
        assert!(after(&mut own, level, None, None).is_some());
        assert_eq!(run(&own, 200.0, false), None);
        assert!(run(&own, 200.0, true).is_some());
        assert!(run(&own, 700.0, false).is_some());
    }

    #[test]
    fn detector_gain_is_capped_and_absent_without_a_measure() {
        assert_eq!(detector_gain(None), 1.0);
        assert_eq!(detector_gain(Some(0.5)), 1.0);
        assert_eq!(detector_gain(Some(20.0)), crate::cloud_voice::GEMINI_GAIN_OVER_REPLY);
    }

    #[test]
    fn weak_aec_with_loud_residual_echo_is_marked_leaking() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 1200.0,
            out_rms: 220.0,
            render_rms: 1200.0,
            erle_db: 0.2,
            delay_ms: 156,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 220.0)).collect();
        det.warm(&frame, stats);
        assert!(det.echo_leaking(stats));
    }

    #[test]
    fn quiet_vqe_speaker_like_midi_is_not_marked_leaking() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 8.0,
            out_rms: 12.0,
            render_rms: 900.0,
            erle_db: 0.2,
            delay_ms: 148,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 12.0)).collect();
        det.warm(&frame, stats);
        assert!(!det.echo_leaking(stats));
    }

    /// Прошивка убрала эхо сама: громкий голос хозяина — не просочившееся эхо, и «стоп» не ждёт.
    #[test]
    fn voice_is_not_an_echo_when_firmware_removed_it() {
        let mut det = DoubleTalkDetector::default();
        let quiet = CaptureStats {
            in_rms: 3.0,
            out_rms: 3.0,
            render_rms: 2500.0,
            erle_db: 0.2,
            delay_ms: 176,
            echo_active: false,
            converged: true,
            firmware_clean: true,
        };
        for _ in 0..100 {
            assert!(!det.observe(&[3, -3].repeat(80), false, quiet));
        }
        let loud = CaptureStats { in_rms: 600.0, out_rms: 600.0, ..quiet };
        let mut heard = false;
        for k in 0..12 {
            let frame: Vec<_> = (0..160).map(|n| speech(k * 160 + n, 600.0)).collect();
            assert!(!det.echo_leaking(loud) && !det.is_residual_echo(loud));
            heard |= det.observe(&frame, true, loud);
        }
        assert!(heard);
        let summary = det.reset().unwrap();
        assert_eq!(summary.firmware_clean, 1.0);
        assert!(summary.to_string().contains("прошивка справилась сама 100%"));
    }

    #[test]
    fn converged_aec_is_not_marked_leaking() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 1200.0,
            out_rms: 120.0,
            render_rms: 1200.0,
            erle_db: 18.0,
            delay_ms: 40,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let frame: Vec<_> = (0..160).map(|n| speech(n, 120.0)).collect();
        det.warm(&frame, stats);
        assert!(!det.echo_leaking(stats));
    }

    #[test]
    fn short_syllables_across_unvoiced_gap_still_trigger() {
        let mut det = DoubleTalkDetector::default();
        for i in 0..16 {
            let part: Vec<i16> = (i * 160..(i + 1) * 160)
                .map(|n| {
                    if (4..8).contains(&i) {
                        (n % 9) as i16 - 4
                    } else {
                        speech(n, 360.0)
                    }
                })
                .collect();
            if det.observe(&part, true, converged_stats(500.0, 220.0)) {
                assert!(i >= 4);
                return;
            }
        }
        panic!("did not trigger across short unvoiced gap");
    }

    #[test]
    fn hum_noise_click_and_low_residual_echo_do_not_trigger() {
        let mut det = DoubleTalkDetector::default();
        let mut seed = 53u32;
        for i in 0..200 {
            let mut frame = [0i16; 160];
            for (j, x) in frame.iter_mut().enumerate() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *x = if i < 80 {
                    (50. * (j as f32 * 0.03927).sin()) as i16
                } else {
                    ((seed >> 26) as i16 - 32).clamp(-45, 45)
                };
            }
            if i == 42 {
                frame[88] = 27000;
            }
            let stats = converged_stats(800.0, rms(&frame) as f32);
            assert!(!det.observe(&frame, true, stats), "false trigger on frame {i}");
        }
    }

    #[test]
    fn loud_user_speech_does_not_poison_noise_floor() {
        let mut det = DoubleTalkDetector::default();
        let baseline = det.floor();
        for i in 0..30 {
            let loud: Vec<i16> = (i * 160..(i + 1) * 160).map(|k| speech(k, 8000.0)).collect();
            let _ = det.observe(&loud, true, converged_stats(8000.0, 5000.0));
        }
        assert!(det.is_triggered());
        det.reset();
        assert!(
            det.floor() <= baseline + 5.0,
            "floor poisoned by voice: before={baseline}, after={}",
            det.floor()
        );
    }

    #[test]
    fn lite_loud_echo_burst_and_reverb_tail_do_not_trigger() {
        let mut det = DoubleTalkDetector::default();
        let boost = |frame: &[i16]| crate::cloud_voice::louder(&super::super::boost(frame, 5), 1.8);
        let burst_stats = CaptureStats {
            in_rms: 1769.0,
            out_rms: 157.0,
            render_rms: 1800.0,
            erle_db: 13.4,
            delay_ms: 144,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        for i in 0..12 {
            let raw: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 220.0)).collect();
            let detect = boost(&raw);
            assert!(det.is_residual_echo(burst_stats));
            assert!(!det.observe(&detect, false, burst_stats), "burst echo triggered at {i}");
        }
        let tail_stats = CaptureStats {
            in_rms: 200.0,
            out_rms: 150.0,
            render_rms: 300.0,
            erle_db: 11.3,
            delay_ms: 144,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        for i in 12..17 {
            let raw: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 210.0)).collect();
            let detect = boost(&raw);
            assert!(det.is_residual_echo(tail_stats));
            assert!(!det.observe(&detect, false, tail_stats), "reverb tail triggered at {i}");
        }
    }

    #[test]
    fn lite_first_reply_weak_erle_is_marked_leaking_and_residual() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 167.0,
            out_rms: 124.0,
            render_rms: 900.0,
            erle_db: 0.2,
            delay_ms: 144,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let frame: Vec<i16> = (0..160).map(|n| speech(n, 180.0)).collect();
        det.warm(&frame, stats);
        assert!(det.echo_leaking(stats));
        for i in 0..16 {
            let f: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 180.0)).collect();
            assert!(!det.observe(&f, false, stats), "weak ERLE triggered at {i}");
        }
    }

    #[test]
    fn real_user_speech_over_lite_echo_still_triggers() {
        for human in [true, false] {
            let mut det = DoubleTalkDetector::default();
            let stats = CaptureStats {
                in_rms: 1769.0,
                out_rms: 620.0,
                render_rms: 1800.0,
                erle_db: 13.4,
                delay_ms: 144,
                echo_active: true,
                converged: true,
                firmware_clean: false,
            };
            let mut hit_ms = None;
            for i in 0..16 {
                let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 850.0)).collect();
                if det.observe(&frame, human, stats) {
                    hit_ms = Some((i + 1) * 10);
                    break;
                }
            }
            let elapsed = hit_ms.expect("real speech over Lite echo must trigger");
            assert!(elapsed <= 120, "human={human} took {elapsed}ms");
        }
    }

    #[test]
    fn echo_leaking_clears_when_quiet_reply_echo_subsides() {
        let mut det = DoubleTalkDetector::default();
        let spike = CaptureStats {
            in_rms: 500.0,
            out_rms: 300.0,
            render_rms: 1200.0,
            erle_db: 0.2,
            delay_ms: 140,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let f_spike: Vec<i16> = (0..160).map(|n| speech(n, 300.0)).collect();
        det.warm(&f_spike, spike);
        assert!(det.echo_leaking(spike));
        let quiet = CaptureStats {
            in_rms: 67.0,
            out_rms: 49.0,
            render_rms: 400.0,
            erle_db: 0.2,
            delay_ms: 140,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        for i in 0..20 {
            let f: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 49.0)).collect();
            let _ = det.observe(&f, false, quiet);
        }
        assert!(!det.echo_leaking(quiet), "leaking should decay once quiet echo subsides");
    }

    #[test]
    fn normal_user_speech_triggers_during_lite_weak_erle() {
        let mut det = DoubleTalkDetector::default();
        let stats = CaptureStats {
            in_rms: 320.0,
            out_rms: 240.0,
            render_rms: 900.0,
            erle_db: 0.2,
            delay_ms: 136,
            echo_active: true,
            converged: true,
            firmware_clean: false,
        };
        let mut hit_ms = None;
        for i in 0..16 {
            let frame: Vec<i16> = (i * 160..(i + 1) * 160).map(|n| speech(n, 480.0)).collect();
            if det.observe(&frame, false, stats) {
                hit_ms = Some((i + 1) * 10);
                break;
            }
        }
        let elapsed = hit_ms.expect("normal user speech during weak ERLE must trigger");
        assert!(elapsed <= 120, "took {elapsed}ms");
    }
}
