//! Глаза EMO (робот Living.AI) на матрице Станции Макс 25×16 и свет её кольца (24 диода).
//!
//! Формы и движения сняты с настоящего EMO по кадрам: два мягких «леденца», улыбка куполом, смех дугами,
//! злость клиньями к переносице, обида сползает вниз и дрожит. Эмоция у него не картинка, а сценка из
//! нескольких поз. Между формами он смыкает глаза в широкую черту, просыпается так: черта, высокие
//! столбики, глаза. Голова всё время немного живёт: наклоняется, оглядывается, подпрыгивает.
//! Замирать нельзя: на 25 точках стоящая картинка с редкими движениями выглядит как 1 кадр в секунду.

use crate::led::Mode;
use crate::led_face::{Expression, Mood};
use std::f64::consts::{PI, TAU};

pub(super) const W: usize = 25;
pub(super) const H: usize = 16;
pub(super) const SCREEN_BYTES: usize = W * H * 3;
pub(crate) const RING: usize = 24;

pub(super) type ScreenPixels = [u8; SCREEN_BYTES];
pub(super) type RingRgb = [[f64; 3]; RING];

const CX: f64 = 12.5;
const MIDDLE: f64 = H as f64 / 2.0;
/// Глаза EMO стоят чуть выше середины экрана.
const CY: f64 = 7.5;
/// Размеры сняты с EMO: глаз почти круглый, просвет — треть глаза.
const EYE: f64 = 9.0;
const GAP: f64 = 3.0;
const CORNER: f64 = 3.8;
/// Край глаза темнее середины: у EMO он мягкий, как у подушечки.
const RIM: f64 = 0.34;
/// Подвыборок на сторону точки: гладкие края у дуг и сердец.
const SUB: usize = 5;
/// Диод в полсилы кажется глазу почти ярким, и круглый угол выглядел прямым.
const GAMMA: f64 = 1.8;

/// Как меняются ширина и высота глаза: (секунда, ширина, высота) в долях от обычных.
type Keys = &'static [(f64, f64, f64)];
const BLINK: Keys = &[(0.0, 1.0, 1.0), (0.04, 1.28, 0.36), (0.075, 1.34, 0.0), (0.105, 1.34, 0.0), (0.145, 1.26, 0.36),
    (0.18, 0.95, 1.06), (0.22, 1.0, 1.0)];
const CLOSE: Keys = &[(0.0, 1.0, 1.0), (0.035, 1.28, 0.36), (0.07, 1.34, 0.0)];
const OPEN: Keys = &[(0.0, 1.34, 0.0), (0.04, 1.26, 0.36), (0.085, 0.86, 1.18), (0.13, 1.05, 0.95), (0.17, 1.0, 1.0)];
const WAKE: Keys = &[(0.0, 0.35, 0.0), (0.08, 1.34, 0.0), (0.105, 1.34, 0.0), (0.145, 0.55, 1.6), (0.185, 0.55, 1.6), (0.235, 1.14, 0.82),
    (0.285, 0.94, 1.08), (0.33, 1.0, 1.0)];

fn at_key(keys: Keys, t: f64) -> (f64, f64) {
    let next = keys.iter().position(|k| k.0 > t).unwrap_or(keys.len());
    if next == 0 { return (keys[0].1, keys[0].2); }
    if next == keys.len() { return (keys[next - 1].1, keys[next - 1].2); }
    let (a, b) = (keys[next - 1], keys[next]);
    let u = (t - a.0) / (b.0 - a.0);
    (a.1 + (b.1 - a.1) * u, a.2 + (b.2 - a.2) * u)
}

fn length(keys: Keys) -> f64 {
    keys[keys.len() - 1].0
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Поза EMO: одна форма глаз. Из поз складываются эмоции.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Act {
    Plain,
    /// Распахнул глаза.
    Wide,
    /// Свёл глаза вместе: разглядывает.
    Near,
    /// Наклонил голову, один глаз больше другого.
    Curious,
    Side,
    Up,
    /// Улыбка: снизу глаз прямой, сверху купол.
    Dome,
    /// Смеётся: дуги.
    Smile,
    /// Веки наполовину прикрыты сверху.
    Smug,
    /// То же, а под глазами искрится: у EMO так перед свиданием.
    Shine,
    /// Закрыл глаза: черта.
    Slit,
    Angry,
    /// Обиделся: внешние углы опущены, глаза сползают вниз.
    Droop,
    /// Всхлипывает: веки мелко дрожат.
    Sob,
    Tired,
    /// Любуется: глаза пульсируют, вокруг них свечение.
    Glow,
    Heart,
    Cross,
    Small,
}

/// Сценка эмоции: позы по кругу и сколько каждая длится.
type Script = &'static [(Act, f64)];

fn script(mood: Mood) -> Script {
    use Act::*;
    match mood {
        Mood::Kind => &[(Dome, 2.2), (Plain, 0.7), (Dome, 1.8), (Smile, 1.2)],
        Mood::Happy => &[(Smile, 2.2), (Shine, 1.8), (Wide, 0.5), (Smile, 1.8)],
        Mood::Laugh => &[(Smile, 2.6), (Slit, 0.25), (Smile, 2.0), (Wide, 0.4)],
        Mood::Angry => &[(Angry, 2.6), (Wide, 0.3), (Angry, 3.0)],
        Mood::Sad => &[(Droop, 2.6), (Sob, 1.0), (Droop, 1.4), (Smug, 0.9)],
        Mood::Surprised => &[(Wide, 0.7), (Glow, 3.6)],
        Mood::Love => &[(Heart, 2.6), (Smile, 0.9), (Heart, 2.4)],
        Mood::Sleepy => &[(Tired, 2.4), (Slit, 0.9), (Plain, 0.4)],
        Mood::Meh => &[(Smug, 1.6), (Smug, 1.4), (Slit, 1.3), (Side, 0.9)],
    }
}

/// Глаз из дуг: верхний и нижний край заданы отдельно, поэтому любая поза плавно перетекает в другую.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Eye {
    w: f64,
    h: f64,
    x: f64,
    y: f64,
    /// Скругление верхних углов: вбок и вниз.
    top: (f64, f64),
    bottom: (f64, f64),
    /// На сколько верхний край ниже у переносицы (меньше нуля — у виска).
    lid: f64,
    /// На сколько нижний край выгнут вверх.
    arch: f64,
}

const PARTS: usize = 10;

impl Eye {
    fn new(w: f64, h: f64) -> Self {
        Self { w, h, x: 0.0, y: 0.0, top: (CORNER, CORNER), bottom: (CORNER, CORNER), lid: 0.0, arch: 0.0 }
    }

    fn parts(&self) -> [f64; PARTS] {
        [self.w, self.h, self.x, self.y, self.top.0, self.top.1, self.bottom.0, self.bottom.1, self.lid, self.arch]
    }

    fn from_parts(p: [f64; PARTS]) -> Self {
        Self { w: p[0], h: p[1], x: p[2], y: p[3], top: (p[4], p[5]), bottom: (p[6], p[7]), lid: p[8], arch: p[9] }
    }

    /// Насколько точка глубоко внутри глаза (меньше нуля — снаружи). Координаты от его середины; `side`: -1 — левый, 1 — правый.
    fn depth(&self, x: f64, y: f64, side: f64) -> f64 {
        let (hw, hh) = (self.w / 2.0, self.h / 2.0);
        let beside = hw - x.abs();
        let x = x.clamp(-hw, hw);
        // На сколько скруглённый угол съедает край в этом столбце.
        let corner = |(rx, ry): (f64, f64)| {
            let (rx, ry) = (rx.clamp(0.0, hw), ry.clamp(0.0, self.h));
            let into = x.abs() - (hw - rx);
            if into <= 0.0 || rx <= 0.0 { 0.0 } else { ry * (1.0 - (1.0 - (into / rx).powi(2)).max(0.0).sqrt()) }
        };
        // 0 у виска, 1 у переносицы.
        let inner = 0.5 - side * x / self.w;
        let drop = if self.lid > 0.0 { self.lid * inner } else { -self.lid * (1.0 - inner) };
        let arch = self.arch * (1.0 - (x / hw).powi(2)).max(0.0).sqrt();
        beside.min(y + hh - corner(self.top) - drop).min(hh - corner(self.bottom) - arch - y)
    }
}

fn in_heart(x: f64, y: f64, size: f64) -> f64 {
    // Два круга и клин под ними: выемка сверху видна и на восьми точках.
    let (u, v) = (x.abs() * 9.0 / size, y * 9.0 / size);
    let circle = 2.45 - (u - 2.15).hypot(v + 1.9);
    circle.max((v + 1.9).min(4.6 * (1.0 - (v + 1.9) / 6.4) - u)) * size / 9.0
}

fn in_cross(x: f64, y: f64, size: f64) -> f64 {
    let (u, v) = (x * 8.0 / size, y * 8.0 / size);
    (4.0 - u.abs()).min(4.0 - v.abs()).min(1.45 - (u - v).abs().min((u + v).abs())) * size / 8.0
}

#[derive(Clone, Copy, Debug)]
struct Spring {
    pos: f64,
    vel: f64,
}

impl Spring {
    fn new(pos: f64) -> Self {
        Self { pos, vel: 0.0 }
    }

    fn step(&mut self, target: f64, omega: f64, zeta: f64, dt: f64) {
        // Шаг кадра для быстрых пружин велик: считаем мелкими частями.
        for _ in 0..4 {
            let dt = dt / 4.0;
            self.vel += (omega * omega * (target - self.pos) - 2.0 * zeta * omega * self.vel) * dt;
            self.pos += self.vel * dt;
        }
        // Доехал — встал ровно на точки матрицы.
        if (self.pos - target).abs() < 0.05 && self.vel.abs() < 1.0 {
            *self = Self::new(target);
        }
    }
}

/// Что глаза делают прямо сейчас, кроме самой позы.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Motion {
    Rest,
    Blink,
    Wake,
    /// Смыкаются, чтобы открыться уже другими.
    Close,
    Open,
}

/// Поза на сцене: с какого мгновения, сколько продлится и в какую сторону.
#[derive(Clone, Copy, Debug)]
struct Turn {
    act: Act,
    at: f64,
    hold: f64,
    dir: f64,
}

pub(super) struct MaxFace {
    clock: f64,
    shown: Option<Expression>,
    shown_at: f64,
    turn: Turn,
    /// Номер позы в сценке.
    step: usize,
    next: Option<Turn>,
    motion: Motion,
    motion_at: f64,
    blink_at: f64,
    twice: bool,
    eyes: [[Spring; PARTS]; 2],
    /// Голова: вбок, вниз и наклон в радианах.
    head: [Spring; 3],
    voice: Spring,
    hear: f64,
    /// Насколько голова плывёт сама по себе: от 0 после пробуждения до `lively`.
    drift: f64,
    lively: f64,
    /// Ритм музыки (подъём/кач головы, сжатие на бочке, смена поз на долях).
    beat_count: u64,
    beat_bob: Spring,
    beat_sway: Spring,
    beat_tilt: Spring,
    beat_squash: Spring,
    beat_energy: f64,
    beat_kick: f64,
    beat_hats: f64,
    music_pose_idx: usize,
    music_pose_beats: u32,
    seed: u32,
}

impl Default for MaxFace {
    fn default() -> Self {
        let rest = Eye::new(EYE, EYE).parts().map(Spring::new);
        Self {
            clock: 0.0,
            shown: None,
            shown_at: 0.0,
            turn: Turn { act: Act::Plain, at: 0.0, hold: 1.0, dir: 1.0 },
            step: 0,
            next: None,
            motion: Motion::Rest,
            motion_at: 0.0,
            blink_at: 0.0,
            twice: false,
            eyes: [rest; 2],
            head: [Spring::new(0.0); 3],
            voice: Spring::new(0.0),
            hear: 0.0,
            drift: 0.0,
            lively: 1.0,
            beat_count: 0,
            beat_bob: Spring::new(0.0),
            beat_sway: Spring::new(0.0),
            beat_tilt: Spring::new(0.0),
            beat_squash: Spring::new(0.0),
            beat_energy: 0.0,
            beat_kick: 0.0,
            beat_hats: 0.0,
            music_pose_idx: 0,
            music_pose_beats: 0,
            seed: 0x9e37_79b9,
        }
    }
}

impl MaxFace {
    fn rand01(&mut self) -> f64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        f64::from(self.seed) / f64::from(u32::MAX)
    }

    pub(super) fn reset(&mut self) {
        *self = Self { clock: self.clock, seed: self.seed, ..Self::default() };
    }

    fn begin(&mut self, motion: Motion) {
        self.motion = motion;
        self.motion_at = self.clock;
    }

    fn show(&mut self, expr: Expression) {
        self.shown = Some(expr);
        self.shown_at = self.clock;
        self.step = 0;
        let turn = self.choose(expr);
        self.play(turn);
    }

    /// Глаза сомкнуты: встаём сразу в новую позу.
    fn play(&mut self, turn: Turn) {
        self.turn = Turn { at: self.clock, ..turn };
        self.next = None;
        self.eyes = [-1.0, 1.0].map(|side| self.pose(side).parts().map(Spring::new));
        self.blink_at = self.clock + 1.6 + self.rand01() * 1.8;
        self.twice = false;
    }

    /// Следующая поза: у эмоций по сценке, в разговоре — вперемешку, чтобы лицо не застывало.
    fn choose(&mut self, expr: Expression) -> Turn {
        use Expression::{Mode as M, Mood as E};
        let step = self.step;
        self.step += 1;
        let (r, long) = (self.rand01(), self.rand01());
        let dir = if self.rand01() < 0.5 { -1.0 } else { 1.0 };
        let turn = |act, hold, dir| Turn { act, at: 0.0, hold, dir };
        let mix = |table: &[(Act, f64, f64, f64)]| {
            let mut left = r;
            for &(act, share, from, to) in table {
                if left < share { return turn(act, from + (to - from) * long, dir); }
                left -= share;
            }
            turn(Act::Plain, 1.2, dir)
        };
        let back = step > 0 && self.turn.act != Act::Plain && long < 0.55;
        match expr {
            E(mood) => {
                let script = script(mood);
                let (act, hold) = script[step % script.len()];
                turn(act, hold, if step % 2 == 0 { 1.0 } else { -1.0 })
            }
            M(Mode::Listening) if step == 0 => turn(Act::Plain, 1.0, dir),
            M(Mode::Speaking) if step == 0 => turn(Act::Plain, 0.7, dir),
            // Отвлёкся — и снова на собеседника.
            M(Mode::Listening | Mode::Speaking) if back => turn(Act::Plain, 0.8 + 1.4 * r, dir),
            M(Mode::Listening) => mix(&[(Act::Side, 0.24, 0.6, 1.2), (Act::Curious, 0.24, 1.0, 1.8), (Act::Near, 0.20, 0.9, 1.6),
                (Act::Dome, 0.20, 1.1, 1.8), (Act::Up, 0.12, 0.5, 0.9)]),
            M(Mode::Speaking) => mix(&[(Act::Dome, 0.34, 1.2, 2.4), (Act::Smile, 0.16, 0.9, 1.5), (Act::Curious, 0.18, 1.0, 1.7),
                (Act::Side, 0.14, 0.6, 1.0), (Act::Near, 0.10, 0.8, 1.4), (Act::Wide, 0.08, 0.4, 0.7)]),
            // Думает так: смотрит вверх вбок, потом в другую сторону.
            M(Mode::Thinking) => turn(Act::Up, 1.1, if step % 2 == 0 { 1.0 } else { -1.0 }),
            M(Mode::Bluetooth) => turn(Act::Small, 0.9, if step % 2 == 0 { 1.0 } else { -1.0 }),
            M(Mode::Error) => turn(Act::Cross, 60.0, 1.0),
            M(Mode::Alarm) => turn(Act::Wide, 60.0, 1.0),
            M(Mode::Off) => turn(Act::Plain, 60.0, 1.0),
        }
    }

    /// Одни позы перетекают друг в друга, между другими EMO смыкает глаза.
    fn blinks_between(from: Act, to: Act) -> bool {
        let kind = |act| match act {
            Act::Dome => 1,
            Act::Smile => 2,
            Act::Heart => 3,
            Act::Cross => 4,
            _ => 0,
        };
        kind(from) != kind(to)
    }

    fn step(&mut self, expr: Expression, dt: f64, voice: Option<f64>, hear: f64) {
        let dt = dt.clamp(0.004, 0.08);
        self.clock += dt;
        let loud = voice.unwrap_or(0.0).clamp(0.0, 1.0);
        self.voice.step(loud, 46.0, 0.7, dt);
        self.hear += (hear.clamp(0.0, 1.0) - self.hear) * (1.0 - (-dt / 0.07).exp());
        match self.shown {
            None => {
                self.show(expr);
                self.begin(Motion::Wake);
            }
            Some(shown) if shown != expr && self.motion != Motion::Close => self.begin(Motion::Close),
            Some(shown) if shown == expr && self.motion == Motion::Rest && self.clock - self.turn.at >= self.turn.hold => {
                let next = self.choose(expr);
                if Self::blinks_between(self.turn.act, next.act) {
                    self.next = Some(next);
                    self.begin(Motion::Close);
                } else {
                    self.turn = Turn { at: self.clock, ..next };
                }
            }
            _ => {}
        }
        let spent = self.clock - self.motion_at;
        match self.motion {
            Motion::Close if spent >= length(CLOSE) => {
                match self.next.filter(|_| self.shown == Some(expr)) {
                    Some(next) => self.play(next),
                    None => self.show(expr),
                }
                self.begin(Motion::Open);
            }
            Motion::Open if spent >= length(OPEN) => self.begin(Motion::Rest),
            Motion::Wake if spent >= length(WAKE) => self.begin(Motion::Rest),
            Motion::Blink if spent >= length(BLINK) => self.begin(Motion::Rest),
            Motion::Rest => {
                let blinks = !matches!(self.turn.act, Act::Slit | Act::Smile | Act::Heart | Act::Cross | Act::Glow | Act::Sob);
                if blinks && self.clock >= self.blink_at {
                    self.begin(Motion::Blink);
                    // Иногда EMO моргает два раза подряд.
                    self.twice = !self.twice && self.rand01() < 0.25;
                    self.blink_at = self.clock + if self.twice { length(BLINK) + 0.06 } else { 2.2 + self.rand01() * 2.6 };
                }
            }
            _ => {}
        }
        for (i, side) in [-1.0, 1.0].into_iter().enumerate() {
            let pose = self.pose(side).parts();
            for (spring, target) in self.eyes[i].iter_mut().zip(pose) {
                spring.step(target, 34.0, 0.74, dt);
            }
        }
        let nod = self.nod();
        for (spring, target) in self.head.iter_mut().zip(nod) {
            spring.step(target, 15.0, 0.8, dt);
        }
        if self.motion != Motion::Wake { self.drift += (self.lively - self.drift) * (1.0 - (-dt / 0.5).exp()); }
    }

    /// Голова всё время чуть плывёт, а глаза дышат: вбок, вниз, наклон и высота глаза. Периоды не кратны, повтора не видно.
    fn float(&self) -> [f64; 4] {
        let wave = |period: f64, from: f64| (TAU * (self.clock / period + from)).sin();
        [0.32 * wave(4.7, 0.0) + 0.24 * wave(2.3, 0.2), 0.42 * wave(3.1, 0.1) + 0.2 * wave(1.7, 0.35), 0.03 * wave(5.3, 0.1), 0.5 * wave(2.6, 0.6)]
            .map(|v| v * self.drift)
    }

    /// Куда повёрнута голова: вбок, вниз и наклон.
    fn nod(&self) -> [f64; 3] {
        let Turn { act, at, dir, .. } = self.turn;
        let t = self.clock - at;
        let sway = |period: f64| (TAU * t / period).sin();
        match act {
            // Перевёл взгляд и ещё чуть доводит его.
            Act::Side => [dir * (1.4 + 0.7 * smoothstep(0.0, 1.2, t)), 0.0, 0.0],
            Act::Up => [dir * (0.9 + 0.9 * smoothstep(0.0, 1.1, t)), -1.6 - 0.6 * (PI * t / 1.1).sin(), 0.05 * dir],
            // Водит глазами из стороны в сторону без остановок.
            Act::Small => [-2.5 * dir * (PI * t / 0.9).cos(), 0.0, 0.0],
            Act::Curious => [0.0, 0.0, 0.13 * dir],
            Act::Dome => [1.2 * dir * sway(2.4), 0.0, 0.09 * dir * sway(2.4)],
            // Смеётся и качает головой, подпрыгивая на каждом качке.
            Act::Smile => [0.8 * dir * sway(0.9), 0.8 - 1.8 * (PI * (t / 0.45).fract()).sin(), 0.15 * dir * sway(0.9)],
            Act::Smug if self.shown == Some(Expression::Mood(Mood::Sad)) => [0.0, 3.0, 0.0],
            Act::Smug => [dir, 0.0, 0.0],
            Act::Shine => [0.0, 0.0, 0.12 * dir * if (t / 0.8) as u64 % 2 == 0 { 1.0 } else { -1.0 }],
            // Вздыхает: закрыл глаза и опустил голову. Засыпая, он её уже опустил.
            Act::Slit if self.shown != Some(Expression::Mood(Mood::Sleepy)) && t < 0.35 => [0.0; 3],
            Act::Slit => [0.0, 3.0, 0.0],
            Act::Angry => [0.0, 0.5, 0.0],
            Act::Droop => [0.0, 2.5 * smoothstep(0.0, 1.1, t), 0.05 * sway(3.0)],
            Act::Sob => [0.0, 3.0, 0.0],
            Act::Tired => [0.0, 2.5 * smoothstep(0.3, 2.2, t), 0.0],
            _ => [0.0; 3],
        }
    }

    /// Форма глаза в нынешней позе. Числа — доли глаза EMO, перенесённые на девять точек.
    fn pose(&self, side: f64) -> Eye {
        let Turn { act, at, dir, .. } = self.turn;
        let t = self.clock - at;
        let near = side * dir > 0.0;
        let speaking = self.shown == Some(Expression::Mode(Mode::Speaking));
        let voice = if speaking { self.voice.pos.clamp(-0.1, 1.15) } else { 0.0 };
        let sharp = (0.8, 0.8);
        let mut eye = match act {
            Act::Plain | Act::Small => {
                let size = if act == Act::Small { 6.0 } else { EYE };
                Eye::new(size, size + 1.4 * self.hear)
            }
            Act::Wide => Eye { top: (4.2, 4.2), bottom: (4.2, 4.2), ..Eye::new(EYE, 11.0) },
            Act::Near => Eye { x: -side, ..Eye::new(EYE, EYE + 1.0) },
            Act::Curious => if near { Eye::new(EYE, EYE + 1.0) } else { Eye::new(8.0, 6.0) },
            // Повернулся: дальний глаз меньше, как у EMO на выпуклом экране.
            Act::Side => if near { Eye { x: -side, ..Eye::new(EYE, EYE) } } else { Eye::new(8.0, 7.0) },
            Act::Up => if near { Eye::new(8.0, 8.0) } else { Eye::new(8.0, 6.0) },
            Act::Dome => Eye { y: 0.5, top: (3.6, 3.2), bottom: sharp, arch: 0.5, ..Eye::new(EYE, 5.0) },
            Act::Smile => Eye { y: 0.5, top: (4.5, 3.6), bottom: (0.6, 0.6), arch: 2.0, ..Eye::new(EYE, 5.0) },
            Act::Smug | Act::Shine => Eye { y: 0.5, top: sharp, bottom: (2.8, 2.4), ..Eye::new(EYE, 4.0) },
            Act::Slit => Eye { top: (0.3, 0.3), bottom: (0.3, 0.3), ..Eye::new(10.0, 1.0) },
            Act::Angry => Eye { y: 0.5, top: sharp, bottom: (1.4, 1.2), lid: 3.4, ..Eye::new(EYE + 0.8, 6.0) },
            Act::Droop | Act::Sob => Eye { top: (2.0, 1.6), bottom: (2.0, 2.0), lid: -3.0, ..Eye::new(EYE + 0.4, 6.4) },
            Act::Tired => {
                let open = 5.0 - 2.6 * smoothstep(0.6, 2.2, t);
                Eye { y: 0.5, top: (1.6, 1.2), bottom: (2.2, 1.6), ..Eye::new(EYE + 0.6, open) }
            }
            Act::Glow => {
                let k = self.glow();
                Eye { x: -side * 0.5 * k, ..Eye::new(8.0 + 1.6 * k, 8.0 + 1.6 * k) }
            }
            Act::Heart | Act::Cross => Eye::new(EYE, EYE),
        };
        // Говорит: голос приподнимает и вытягивает глаза.
        if speaking {
            eye.y -= 0.7 * voice;
            eye.w -= 0.5 * voice;
            eye.h += if matches!(act, Act::Dome | Act::Smile) { 0.8 * voice } else { 3.0 * voice - 1.0 };
        }
        eye
    }

    /// Как сильно сейчас светятся глаза: EMO любуется, и они мерно растут и сжимаются.
    fn glow(&self) -> f64 {
        0.5 - 0.5 * (TAU * (self.clock - self.turn.at) / 1.2).cos()
    }

    /// Дрожь поверх позы: пружины её не сглаживают.
    fn tremble(&self, side: f64) -> (f64, f64, f64) {
        let t = self.clock - self.turn.at;
        let fast = |hz: f64| (TAU * hz * t).sin();
        match (self.turn.act, self.shown) {
            (Act::Angry, _) if t < 0.5 || (1.4..1.75).contains(&t) => (0.6 * fast(11.0), 0.0, 0.0),
            (Act::Sob, _) => (0.0, 0.0, -1.6 + 1.6 * fast(9.0)),
            (Act::Smile, Some(Expression::Mood(Mood::Laugh))) => (0.0, 0.6 * side * fast(5.5), 0.0),
            (Act::Cross, _) => (1.4 * fast(5.0) * (-t * 4.0).exp(), 0.0, 0.0),
            (Act::Wide, Some(Expression::Mode(Mode::Alarm))) => {
                let beat = (t * 2.2).fract();
                (0.0, if beat < 0.16 { -1.0 } else { 0.0 }, if beat < 0.5 { 1.0 } else { -3.0 })
            }
            _ => (0.0, 0.0, 0.0),
        }
    }

    fn squash(&self) -> (f64, f64) {
        let t = self.clock - self.motion_at;
        match self.motion {
            Motion::Rest => (1.0, 1.0),
            Motion::Blink => at_key(BLINK, t),
            Motion::Wake => at_key(WAKE, t),
            Motion::Close => at_key(CLOSE, t),
            Motion::Open => at_key(OPEN, t),
        }
    }

    fn step_beat(&mut self, dt: f64, music: Option<&crate::music_meter::Sound>) {
        let dt = dt.clamp(0.004, 0.08);
        if let Some(s) = music
            && (s.loud > 0.025 || s.kick > 0.04 || s.beat)
        {
            let target_energy = (s.loud * 0.75 + s.kick * 0.55).clamp(0.0, 1.0);
            let tau = if target_energy > self.beat_energy { 0.04 } else { 0.22 };
            self.beat_energy += (target_energy - self.beat_energy) * (1.0 - (-dt / tau).exp());
            let kick_in = s.kick.max(if s.beat { 0.85 } else { 0.0 }).clamp(0.0, 1.0);
            self.beat_kick = kick_in.max(self.beat_kick * (-dt / 0.12).exp());
            let h_tau = if s.hats > self.beat_hats { 0.02 } else { 0.10 };
            self.beat_hats += (s.hats.clamp(0.0, 1.0) - self.beat_hats) * (1.0 - (-dt / h_tau).exp());
            if s.beat {
                self.beat_count = self.beat_count.wrapping_add(1);
                self.music_pose_beats = self.music_pose_beats.saturating_add(1);
                let punch = s.kick.max(0.55);
                self.beat_bob.vel += 18.0 * punch;
                self.beat_squash.vel += 10.0 * punch;
            }
            let dir = if self.beat_count % 2 == 0 { 1.0 } else { -1.0 };
            let bass = ((s.bands[0] + s.bands[1] + s.bands[2]) / 3.0).clamp(0.0, 1.0);
            self.beat_bob.step(1.55 * self.beat_kick + 0.45 * bass, 34.0, 0.58, dt);
            self.beat_sway.step(dir * (1.45 * self.beat_energy), 16.0, 0.68, dt);
            self.beat_tilt.step(
                dir * (0.12 * (0.4 + 0.6 * self.beat_kick.max(self.beat_energy))),
                18.0,
                0.68,
                dt,
            );
            self.beat_squash.step(self.beat_kick, 36.0, 0.55, dt);
        } else {
            self.beat_energy *= (-dt / 0.22).exp();
            if self.beat_energy < 0.002 {
                self.beat_energy = 0.0;
            }
            self.beat_kick *= (-dt / 0.12).exp();
            if self.beat_kick < 0.002 {
                self.beat_kick = 0.0;
            }
            self.beat_hats *= (-dt / 0.10).exp();
            if self.beat_hats < 0.002 {
                self.beat_hats = 0.0;
            }
            self.beat_bob.step(0.0, 22.0, 0.78, dt);
            self.beat_sway.step(0.0, 16.0, 0.78, dt);
            self.beat_tilt.step(0.0, 16.0, 0.78, dt);
            self.beat_squash.step(0.0, 24.0, 0.78, dt);
        }
    }

    /// Кадр матрицы 25×16 RGB888 (экран одноцветный, 256 уровней яркости).
    pub(super) fn render_screen(
        &mut self,
        expr: Expression,
        dt: f64,
        voice: Option<f64>,
        hear: f64,
        level: u8,
    ) -> ScreenPixels {
        self.render_screen_with_music(expr, dt, voice, hear, None, level)
    }

    /// То же, но с реакцией глаз и эмоций на бит, бочку и тарелки музыки.
    pub(super) fn render_screen_with_music(
        &mut self,
        expr: Expression,
        dt: f64,
        voice: Option<f64>,
        hear: f64,
        music: Option<&crate::music_meter::Sound>,
        level: u8,
    ) -> ScreenPixels {
        self.step(expr, dt, voice, hear);
        self.step_beat(dt, music);
        let beat_k = match expr {
            Expression::Mode(Mode::Off) => 1.0,
            Expression::Mood(
                Mood::Happy | Mood::Laugh | Mood::Love | Mood::Kind | Mood::Surprised | Mood::Angry,
            ) => 0.95,
            Expression::Mood(Mood::Sad | Mood::Sleepy | Mood::Meh) => 0.50,
            _ => 0.0,
        };
        let groove_on = beat_k > 0.0 && self.beat_energy > 0.01;
        let sq = if groove_on {
            self.beat_squash.pos.clamp(-0.3, 1.2) * beat_k
        } else {
            0.0
        };
        let (kx, ky) = self.squash();
        let t = self.clock - self.turn.at;
        let act = self.turn.act;
        let mut light = [0.0_f64; W * H];
        let mut tall = 0.0_f64;
        for (i, side) in [-1.0_f64, 1.0].into_iter().enumerate() {
            let mut eye = Eye::from_parts(self.eyes[i].map(|s| s.pos));
            let (dx, dy, dh) = self.tremble(side);
            let [fx, fy, turn, breath] = self.float();
            let [hx, hy, tilt] = self.head.map(|s| s.pos);
            let (bhx, bhy, btilt) = if groove_on {
                (self.beat_sway.pos * beat_k, self.beat_bob.pos * beat_k, self.beat_tilt.pos * beat_k)
            } else {
                (0.0, 0.0, 0.0)
            };
            // Закрытые глаза дышат вширь: по высоте черта держится одной строки.
            let open = smoothstep(1.5, 4.0, eye.h);
            let (hx, hy, tilt) = (hx + fx + bhx, hy + fy * open + bhy, tilt + turn + btilt);
            eye.h += breath * open;
            eye.w += if open > 0.0 { -0.4 * breath * open } else { 1.6 * breath };
            if groove_on {
                eye.w *= (1.0 + 0.14 * sq).clamp(0.84, 1.22);
                eye.h = (eye.h * (1.0 - 0.12 * sq + 0.09 * self.beat_hats * beat_k)).max(1.0);
            }
            if act == Act::Sob {
                // Дрожит верхнее веко, нижний край стоит.
                eye.y -= dh / 2.0;
            }
            eye.h = (eye.h + dh).max(1.0);
            let whole = ky >= 0.5;
            if !whole {
                // Почти закрыт: у любой позы это одна и та же черта.
                eye = Eye { x: eye.x, y: eye.y, top: (1.0, 0.4), bottom: (1.0, 0.4), ..Eye::new(EYE, eye.h) };
            }
            eye.w *= kx;
            eye.h = (eye.h * ky).max(1.0);
            tall = tall.max(eye.h);
            // Сомкнутые глаза — ровная черта, с наклоном она рассыпалась бы на ступеньки.
            let tilt = if eye.h < 2.0 { 0.0 } else { tilt * ky.min(1.0) };
            let (ex, ey) = (side * (EYE + GAP) / 2.0 + eye.x + dx, eye.y + dy);
            let mut cx = CX + hx + ex * tilt.cos() - ey * tilt.sin();
            let mut cy = CY + hy + ex * tilt.sin() + ey * tilt.cos();
            if eye.h < 1.5 {
                cy = cy.floor() + 0.5; // черта в одну строку, а не размазана на две
            }
            // Глаз не выходит за край стекла.
            let half = eye.h / 2.0;
            cy = cy.clamp(half.min(H as f64 / 2.0), (H as f64 - half).max(H as f64 / 2.0));
            // Сердце бьётся два раза подряд, а под музыку — прямо в бочку.
            let beat = |at: f64, k: f64| k * (-((t % 1.0 - at) / 0.07).powi(2)).exp();
            let size = if groove_on && self.beat_energy > 0.05 && act == Act::Heart {
                eye.w * (1.0 + 0.20 * self.beat_kick)
            } else {
                eye.w * (1.0 + beat(0.08, 0.14) + beat(0.30, 0.09))
            };
            let wide = if act == Act::Heart { size } else { eye.w };
            let beside = (wide.min(EYE + 2.1) / 2.0 + 1.0).min(CX);
            cx = cx.clamp(beside, W as f64 - beside);
            let (sin, cos) = tilt.sin_cos();
            let local = move |x: f64, y: f64| {
                let (x, y) = (x - cx, y - cy);
                (x * cos + y * sin, y * cos - x * sin)
            };
            if act == Act::Glow && whole {
                let far = Eye { w: eye.w + 1.6, h: eye.h + 1.6, top: (4.2, 4.2), bottom: (4.2, 4.2), ..eye };
                let halo = if groove_on {
                    (0.42 * self.glow()).max(0.55 * self.beat_kick)
                } else {
                    0.42 * self.glow()
                };
                paint(&mut light, halo, (cx, cy), far.w.max(far.h), |x, y| { let (x, y) = local(x, y); far.depth(x, y, side) });
            }
            paint(&mut light, 1.0, (cx, cy), eye.w.max(eye.h).max(size), |x, y| {
                let (x, y) = local(x, y);
                match act {
                    Act::Heart if whole => in_heart(x, y * 1.0 / ky.min(1.0), size),
                    Act::Cross if whole => in_cross(x, y / ky.min(1.0), eye.w),
                    _ => eye.depth(x, y, side),
                }
            });
        }
        if !matches!(act, Act::Heart | Act::Cross) {
            soften(&mut light, RIM * ((tall - 5.0) / 3.0).clamp(0.0, 1.0));
        }
        let hat_spark = groove_on && self.beat_hats > 0.35 && matches!(expr, Expression::Mode(Mode::Off));
        if (act == Act::Shine || hat_spark) && self.motion == Motion::Rest {
            // Искры под глазами: вспыхивают по одной и гаснут, а под музыку подмигивают в тарелки.
            const SPARKS: [(usize, usize); 7] = [(4, 12), (9, 14), (15, 13), (20, 12), (6, 15), (18, 15), (12, 12)];
            for (i, &(x, y)) in SPARKS.iter().enumerate() {
                let p = (t * 1.7 + i as f64 * 0.37).fract();
                let base_sp = if act == Act::Shine {
                    0.75 * (1.0 - (p / 0.3 - 1.0).abs()).max(0.0)
                } else {
                    0.0
                };
                let hat_sp = if hat_spark && ((self.beat_count as usize + i) % 2 == 0) {
                    0.80 * self.beat_hats
                } else {
                    0.0
                };
                let v = &mut light[y * W + x];
                *v = v.max(base_sp.max(hat_sp));
            }
        }
        let mut pixels = [0u8; SCREEN_BYTES];
        for (px, v) in pixels.chunks_exact_mut(3).zip(light) {
            px.fill((v.clamp(0.0, 1.0).powf(GAMMA) * f64::from(level)).round() as u8);
        }
        pixels
    }

    /// Кадр закрытия: `u` от 0 до 1. Картинка сплющивается в черту, черта гаснет, проступают часы.
    pub(super) fn closing(from: &[u8], clock: &[u8], u: f64) -> Vec<u8> {
        if u >= 0.55 {
            let k = ((u - 0.55) / 0.45).min(1.0);
            return clock.iter().map(|&v| (f64::from(v) * k).round() as u8).collect();
        }
        let k = (1.0 - u / 0.4).clamp(0.0, 1.0);
        let fade = 1.0 - smoothstep(0.42, 0.55, u);
        let half = (H as f64 / 2.0 * k).max(0.5);
        let mut out = vec![0u8; SCREEN_BYTES];
        for y in 0..H {
            // Черта закрытых глаз у EMO чуть выше середины экрана.
            let d = y as f64 + 0.5 - if half <= 0.5 { CY } else { MIDDLE };
            if d.abs() > half { continue; }
            for x in 0..W {
                let (lo, hi) = if half <= 0.5 { (0, H) } else {
                    let at = |e: f64| (MIDDLE + e / k).clamp(0.0, H as f64);
                    (at(d - 0.5).floor() as usize, at(d + 0.5).ceil() as usize)
                };
                let v = (lo..hi).map(|row| from[(row * W + x) * 3]).max().unwrap_or(0);
                out[(y * W + x) * 3..][..3].fill((f64::from(v) * fade).round() as u8);
            }
        }
        out
    }

    /// Пластинка: диск с микроканавками, яблоко в такт басу, строб-метки и шлейф направления.
    pub(super) fn render_record(
        visual: crate::vinyl::Visual,
        energy: f64,
        opacity: f64,
        max_level: u8,
    ) -> ScreenPixels {
        let energy = energy.clamp(0.0, 1.0);
        let eff_opacity = (opacity * visual.fade).clamp(0.0, 1.0);
        let max_v = f64::from(max_level) * eff_opacity;
        let (cx, cy, radius) = (W as f64 / 2.0, H as f64 / 2.0, 7.6);
        let delta = visual.speed - 1.0;
        let spin_trail = if visual.touched && delta.abs() > 0.04 {
            (delta.abs() / 0.85).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let trail_len = 0.09 + 0.26 * spin_trail;
        let held = visual.touched && visual.speed < 0.12;
        let label_pulse = if held {
            0.88 + 0.12 * energy
        } else {
            0.68 + 0.32 * energy
        };
        let mut pixels = [0u8; SCREEN_BYTES];
        for y in 0..H {
            for x in 0..W {
                let mut light = 0.0;
                for i in 0..SUB * SUB {
                    let step = |k: usize| (k as f64 + 0.5) / SUB as f64;
                    let (dx, dy) = (x as f64 + step(i % SUB) - cx, y as f64 + step(i / SUB) - cy);
                    let far = dx.hypot(dy);
                    // По часовой стрелке от верха, как кольцо.
                    let along = (dx.atan2(-dy) / TAU - visual.turn).rem_euclid(1.0);
                    let cw_off = along;
                    let ccw_off = 1.0 - along;
                    let off = cw_off.min(ccw_off);
                    let opp = (along - 0.5).abs();
                    let trail = if spin_trail > 0.0 {
                        let wake = if delta >= 0.0 { ccw_off } else { cw_off };
                        (1.0 - wake / trail_len).max(0.0).powi(2) * (0.45 + 0.55 * spin_trail)
                    } else {
                        0.0
                    };
                    let groove = if far >= 4.2 && far <= 7.2 {
                        0.12 + 0.08 * ((far * 4.5).sin() * 0.5 + 0.5)
                    } else {
                        0.14
                    };
                    light += if far > radius || far < 0.75 {
                        0.0
                    } else if far < 2.9 {
                        let label_base = if along < 0.5 { 0.96 } else { 0.42 };
                        (label_base * label_pulse).clamp(0.0, 1.0)
                    } else if far < 3.65 {
                        0.0
                    } else {
                        let needle = (1.0 - off / 0.09).max(0.0);
                        let strobe = (1.0 - opp / 0.06).max(0.0) * 0.62;
                        (groove + 0.86 * needle.max(trail).max(strobe)).clamp(0.0, 1.0)
                    };
                }
                let value = (light / (SUB * SUB) as f64 * max_v).round() as u8;
                pixels[(y * W + x) * 3..][..3].fill(value);
            }
        }
        pixels
    }

    /// Метка на кольце стоит под пальцем и реагирует на направление и скорость скретча.
    pub(super) fn render_record_ring(
        visual: crate::vinyl::Visual,
        energy: f64,
        opacity: f64,
        color: [f64; 3],
    ) -> RingRgb {
        let energy = energy.clamp(0.0, 1.0);
        let eff_opacity = (opacity * visual.fade).clamp(0.0, 1.0);
        let mix_c = |a: [f64; 3], b: [f64; 3], u: f64| -> [f64; 3] {
            let u = u.clamp(0.0, 1.0);
            std::array::from_fn(|i| a[i] * (1.0 - u) + b[i] * u)
        };
        let cyan = [0.0, 0.78, 1.0];
        let base = if color.iter().copied().fold(0.0, f64::max) > 0.08 { color } else { cyan };
        let fast_fwd = if visual.speed > 1.04 {
            ((visual.speed - 1.04) / 0.90).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let slow_down = if visual.speed < 0.96 {
            ((0.96 - visual.speed) / 0.85).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hold = if visual.touched && visual.speed <= 0.08 {
            1.0
        } else {
            0.0
        };
        let tint = if hold > 0.0 {
            mix_c(base, [1.0, 0.62, 0.12], 0.88)
        } else if slow_down > 0.0 {
            let brake_c = mix_c([1.0, 0.62, 0.16], [1.0, 0.30, 0.48], slow_down);
            mix_c(base, brake_c, 0.35 + 0.65 * slow_down)
        } else if fast_fwd > 0.0 {
            mix_c(base, [0.45, 0.96, 1.0], 0.35 + 0.55 * fast_fwd)
        } else {
            base
        };
        let mark = visual.turn.rem_euclid(1.0) * RING as f64;
        let trail_span = if fast_fwd > 0.0 {
            2.6 + (visual.speed - 1.0).clamp(0.0, 2.0) * 2.0
        } else if slow_down > 0.0 {
            2.6 + slow_down * 3.2
        } else {
            2.5
        };
        let base_floor = 0.14 + 0.16 * energy;
        std::array::from_fn(|i| {
            let cw = (i as f64 - mark).rem_euclid(RING as f64);
            let ccw = RING as f64 - cw;
            let away = cw.min(ccw);
            let opp = (away - RING as f64 / 2.0).abs();
            let head_glow = (1.0 - away / 2.4).max(0.0);
            let wake_glow = if fast_fwd > 0.0 {
                (1.0 - ccw / trail_span).max(0.0).powi(2) * (0.45 + 0.55 * fast_fwd)
            } else if slow_down > 0.0 {
                (1.0 - cw / trail_span).max(0.0).powi(2) * (0.45 + 0.55 * slow_down)
            } else if hold > 0.0 {
                (1.0 - away / 3.5).max(0.0).powi(2) * 0.72
            } else {
                0.0
            };
            let strobe = (1.0 - opp / 1.5).max(0.0) * 0.28;
            let glow = (base_floor + 0.94 * head_glow.max(wake_glow).max(strobe)).clamp(0.0, 1.0);
            let px_tint = if head_glow > 0.78 && fast_fwd > 0.0 {
                mix_c(tint, [1.0, 1.0, 1.0], 0.35 * fast_fwd)
            } else {
                tint
            };
            px_tint.map(|c| (c * glow * eff_opacity).clamp(0.0, 1.0))
        })
    }

    pub(super) fn render_music_eyes(
        &mut self,
        dt: f64,
        sound: &crate::music_meter::Sound,
        max_level: u8,
    ) -> ScreenPixels {
        const MUSIC_POSES: [Act; 8] = [
            Act::Dome,
            Act::Plain,
            Act::Smile,
            Act::Curious,
            Act::Shine,
            Act::Glow,
            Act::Dome,
            Act::Wide,
        ];
        if self.shown == Some(Expression::Mode(Mode::Off)) && self.motion == Motion::Rest {
            let big_drop = sound.beat && sound.kick > 0.85 && self.music_pose_beats >= 4;
            let bar_end = sound.beat && self.music_pose_beats >= 8;
            if bar_end || big_drop {
                self.music_pose_beats = 0;
                self.music_pose_idx = (self.music_pose_idx + 1) % MUSIC_POSES.len();
                let target_act = if big_drop && self.music_pose_idx % 2 == 0 {
                    Act::Smile
                } else if big_drop {
                    Act::Shine
                } else {
                    MUSIC_POSES[self.music_pose_idx]
                };
                let dir = if self.beat_count % 2 == 0 { 1.0 } else { -1.0 };
                let next = Turn { act: target_act, at: self.clock, hold: 60.0, dir };
                if Self::blinks_between(self.turn.act, next.act) {
                    self.next = Some(next);
                    self.begin(Motion::Close);
                } else {
                    self.turn = next;
                }
            }
        }
        self.render_screen_with_music(
            Expression::Mode(Mode::Off),
            dt,
            None,
            sound.loud,
            Some(sound),
            max_level,
        )
    }

    /// Синхронная анимация 24-диодного RGB-кольца (`/dev/graphics/fb5`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_ring(
        &self,
        expr: Expression,
        t: f64,
        base_color: [f64; 3],
        hear: f64,
        voice: f64,
        doa_deg: Option<f64>,
    ) -> RingRgb {
        self.render_ring_with_beat(expr, t, base_color, hear, voice, doa_deg, 0.0)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_ring_with_beat(
        &self,
        expr: Expression,
        t: f64,
        base_color: [f64; 3],
        hear: f64,
        voice: f64,
        doa_deg: Option<f64>,
        beat_kick: f64,
    ) -> RingRgb {
        use Expression::{Mode as M, Mood as E};
        let scale = |c: [f64; 3], k: f64| c.map(|v| (v * k).clamp(0.0, 1.0));
        let appear = smoothstep(0.0, 0.28, t);
        let emo_cyan = [0.0, 0.78, 1.0];
        let emo_violet = [0.58, 0.22, 1.0];
        let mix_c = |a: [f64; 3], b: [f64; 3], u: f64| -> [f64; 3] {
            let u = u.clamp(0.0, 1.0);
            std::array::from_fn(|i| a[i] * (1.0 - u) + b[i] * u)
        };
        let has_color = base_color.iter().copied().fold(0.0, f64::max) > 0.08;
        let primary = if has_color { base_color } else { emo_cyan };

        match expr {
            M(Mode::Listening) => {
                let breath = 0.62 + 0.16 * (TAU * t / 2.6).cos() + 0.22 * hear.clamp(0.0, 1.0);
                std::array::from_fn(|i| {
                    let frac = i as f64 / RING as f64;
                    let shimmer = 0.86 + 0.14 * (TAU * (frac * 2.0 - t * 0.55)).sin();
                    let doa_k = match doa_deg {
                        Some(deg) => {
                            let c = deg.rem_euclid(360.0) / 360.0 * RING as f64;
                            let d = (i as f64 - c).rem_euclid(RING as f64);
                            let d = d.min(RING as f64 - d);
                            0.42 + 0.58 * (1.0 - d / 10.0).max(0.0).powi(2)
                        }
                        None => 1.0,
                    };
                    let tint = mix_c(primary, emo_cyan, 0.35 * (0.5 + 0.5 * (TAU * frac + t).sin()));
                    scale(tint, appear * breath * shimmer * doa_k)
                })
            }
            M(Mode::Thinking) => {
                let head = (t * 1.15).rem_euclid(1.0) * RING as f64;
                std::array::from_fn(|i| {
                    let behind = (head - i as f64).rem_euclid(RING as f64);
                    let comet = if behind < 9.0 {
                        (1.0 - behind / 9.0).powf(1.85)
                    } else {
                        0.0
                    };
                    let head2 = (head + RING as f64 * 0.5).rem_euclid(RING as f64);
                    let behind2 = (head2 - i as f64).rem_euclid(RING as f64);
                    let glint = if behind2 < 4.5 {
                        0.45 * (1.0 - behind2 / 4.5).powf(2.0)
                    } else {
                        0.0
                    };
                    let tint = mix_c(emo_cyan, emo_violet, (behind / 9.0).clamp(0.0, 1.0));
                    scale(tint, appear * (0.08 + comet.max(glint)))
                })
            }
            M(Mode::Speaking) => {
                let v = voice.clamp(0.0, 1.0);
                std::array::from_fn(|i| {
                    let frac = i as f64 / RING as f64;
                    let wave = 0.5 + 0.5 * (TAU * (frac * 3.0 + t * 1.4)).cos();
                    let k = appear * (0.28 + 0.52 * v + 0.20 * v * wave);
                    let tint = mix_c(primary, emo_cyan, 0.45 * wave * v);
                    scale(tint, k)
                })
            }
            M(Mode::Alarm) => {
                let pulse = 0.25 + 0.75 * (TAU * t * 1.8).sin().abs();
                let c = [1.0, 0.28, 0.04];
                std::array::from_fn(|i| {
                    let chase = 0.65 + 0.35 * (TAU * (i as f64 / RING as f64 * 2.0 - t * 2.5)).sin();
                    scale(c, pulse * chase)
                })
            }
            M(Mode::Error) => {
                let flash = if t < 1.2 {
                    (PI * t / 0.35).sin().abs()
                } else {
                    0.35
                };
                [[0.95 * flash, 0.08 * flash, 0.08 * flash]; RING]
            }
            M(Mode::Bluetooth) => {
                let head = (t * 0.9).rem_euclid(1.0) * RING as f64;
                std::array::from_fn(|i| {
                    let d = (i as f64 - head).rem_euclid(RING as f64);
                    let d = d.min(RING as f64 - d);
                    let arc = (1.0 - d / 5.0).max(0.0).powf(1.6);
                    scale([0.12, 0.45, 1.0], 0.14 + 0.86 * arc)
                })
            }
            E(mood) => {
                let color = crate::led_midi::vivid(mood.hue());
                let breathe = |period: f64, lo: f64, hi: f64| {
                    lo + (hi - lo) * (0.5 - 0.5 * (TAU * t / period).cos())
                };
                let kick = beat_kick.clamp(0.0, 1.0);
                let beat_mul = if kick > 0.01 { 0.68 + 0.32 * kick } else { 1.0 };
                std::array::from_fn(|i| {
                    let frac = i as f64 / RING as f64;
                    let k = match mood {
                        Mood::Angry => {
                            let p = t % 1.0;
                            0.3 + 0.7 * (-((p / 0.06).powi(2))).exp().max((-(((p - 0.18) / 0.06).powi(2))).exp())
                        }
                        Mood::Love => {
                            let p = t % 1.05;
                            0.22 + 0.78 * (-((p / 0.08).powi(2))).exp().max(0.72 * (-(((p - 0.24) / 0.08).powi(2))).exp())
                        }
                        Mood::Happy => 0.55 + 0.45 * (TAU * (frac * 2.0 - t * 1.1)).sin().abs(),
                        Mood::Laugh => 0.45 + 0.55 * (TAU * (frac * 3.0 + t * 2.6)).sin().abs(),
                        Mood::Surprised => 0.4 + 0.6 * (-(t % 1.6) / 0.35).exp(),
                        Mood::Kind => breathe(3.0, 0.45, 0.88),
                        Mood::Sad => breathe(4.0, 0.12, 0.42),
                        Mood::Sleepy => breathe(5.0, 0.05, 0.25),
                        Mood::Meh => 0.20,
                    };
                    let boosted = (k * beat_mul + if kick > 0.5 { 0.18 * kick } else { 0.0 }).clamp(0.0, 1.0);
                    scale(color, appear * boosted)
                })
            }
            M(Mode::Off) => [[0.0; 3]; RING],
        }
    }
}

/// Притеняет край: точка, рядом с которой темно, светит слабее середины.
fn soften(light: &mut [f64; W * H], rim: f64) {
    if rim <= 0.0 { return; }
    let full = *light;
    let at = |x: Option<usize>, y: Option<usize>| match (x, y) {
        (Some(x), Some(y)) if x < W && y < H => full[y * W + x],
        _ => 0.0,
    };
    for y in 0..H {
        for x in 0..W {
            let (px, py) = (Some(x), Some(y));
            let dark = at(x.checked_sub(1), py).min(at(Some(x + 1), py)).min(at(px, y.checked_sub(1))).min(at(px, Some(y + 1)));
            light[y * W + x] *= 1.0 - rim * (1.0 - dark);
        }
    }
}

/// Закрашивает фигуру: яркость точки — доля её площади внутри. `size` — наибольшая сторона фигуры, `depth` — глубина
/// внутри неё. Край считаем дробно: иначе медленное движение шло бы ступеньками по пятой части точки.
fn paint(light: &mut [f64; W * H], bright: f64, (cx, cy): (f64, f64), size: f64, depth: impl Fn(f64, f64) -> f64) {
    let span = |mid: f64, max: usize| {
        let half = size / 2.0 + 1.0;
        (mid - half).floor().clamp(0.0, max as f64) as usize..(mid + half).ceil().clamp(0.0, max as f64) as usize
    };
    for y in span(cy, H) {
        for x in span(cx, W) {
            let mut hits = 0.0;
            for i in 0..SUB * SUB {
                let step = |k: usize| (k as f64 + 0.5) / SUB as f64;
                hits += (0.5 + depth(x as f64 + step(i % SUB), y as f64 + step(i / SUB)) * SUB as f64).clamp(0.0, 1.0);
            }
            let v = &mut light[y * W + x];
            *v = v.max(bright * hits / (SUB * SUB) as f64);
        }
    }
}

/// Цветной RGB-эквалайзер для экрана Станции Макс (25×16).
#[derive(Default)]
pub(super) struct MaxEq {
    heights: [f64; crate::music_meter::BANDS],
    speed: [f64; crate::music_meter::BANDS],
    peaks: [f64; crate::music_meter::BANDS],
    peak_speed: [f64; crate::music_meter::BANDS],
    hold: [f64; crate::music_meter::BANDS],
    idle: f64,
}

impl MaxEq {
    pub(super) fn active(&self) -> bool {
        self.heights.iter().chain(&self.peaks).any(|&v| v > 0.01)
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn update(&mut self, sound: &crate::music_meter::Sound) {
        const GRAVITY: f64 = 4.2;
        const PEAK_GRAVITY: f64 = 1.9;
        let dt = sound.dt.clamp(0.001, 0.1);
        if sound.bands.iter().all(|&b| b < 0.02) {
            self.idle += dt;
        } else {
            self.idle = 0.0;
        }
        for b in 0..crate::music_meter::BANDS {
            let target = sound.bands[b].clamp(0.0, 1.0);
            if target >= self.heights[b] {
                self.heights[b] += (target - self.heights[b]) * (1.0 - (-dt / 0.018).exp());
                self.speed[b] = 0.0;
            } else {
                self.speed[b] = (self.speed[b] + GRAVITY * dt).min(3.0);
                self.heights[b] = (self.heights[b] - self.speed[b] * dt).max(target);
            }
            let h = self.heights[b];
            if h >= self.peaks[b] {
                self.peaks[b] = h;
                self.peak_speed[b] = 0.0;
                self.hold[b] = 0.30;
            } else if self.hold[b] > 0.0 {
                self.hold[b] -= dt;
            } else {
                self.peak_speed[b] = (self.peak_speed[b] + PEAK_GRAVITY * dt).min(2.0);
                self.peaks[b] = (self.peaks[b] - self.peak_speed[b] * dt).max(h);
            }
        }
    }

    pub(super) fn render_music(
        &mut self,
        style: crate::settings::MusicDisplayStyle,
        sound: &crate::music_meter::Sound,
        t: f64,
        level: u8,
        color: &dyn Fn(f64, f64) -> [f64; 3],
    ) -> ScreenPixels {
        use crate::music_meter::BANDS;
        use crate::settings::MusicDisplayStyle::*;

        self.update(sound);
        let mut pixels = [0u8; SCREEN_BYTES];
        let k = f64::from(level) / 255.0;
        let put = |pixels: &mut ScreenPixels, x: usize, y: usize, rgb: [f64; 3], gain: f64| {
            if x >= W || y >= H {
                return;
            }
            let g = (gain * k).clamp(0.0, 1.0);
            if g <= 0.002 {
                return;
            }
            let off = (y * W + x) * 3;
            let [r, gr, b] = rgb.map(|c| {
                let v = (c.clamp(0.0, 1.0) * g).powf(1.0 / GAMMA);
                (v * 255.0).round().clamp(0.0, 255.0) as u8
            });
            pixels[off] = pixels[off].max(r);
            pixels[off + 1] = pixels[off + 1].max(gr);
            pixels[off + 2] = pixels[off + 2].max(b);
        };
        let cap_tint = |rgb: [f64; 3]| -> [f64; 3] {
            rgb.map(|c| (c * 0.55 + 0.45).clamp(0.0, 1.0))
        };
        let sample = |arr: &[f64; BANDS], pos: f64| -> f64 {
            let q = pos.clamp(0.0, 1.0) * (BANDS - 1) as f64;
            let i = q.floor() as usize;
            let frac = q - i as f64;
            arr[i] * (1.0 - frac) + arr[(i + 1).min(BANDS - 1)] * frac
        };
        // Гладкая сплайн-интерполяция (Catmull-Rom) для волновых режимов Макса.
        let spline_sample = |arr: &[f64; BANDS], pos: f64| -> f64 {
            let q = pos.clamp(0.0, 1.0) * (BANDS - 1) as f64;
            let i = q.floor() as isize;
            let u = q - i as f64;
            let at = |idx: isize| arr[idx.clamp(0, (BANDS - 1) as isize) as usize];
            let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
            let u2 = u * u;
            let u3 = u2 * u;
            let v = 0.5
                * ((2.0 * p1)
                    + (-p0 + p2) * u
                    + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * u2
                    + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * u3);
            v.clamp(0.0, 1.0)
        };
        let draw_bar = |pixels: &mut ScreenPixels, x: usize, band_h: f64, peak_h: f64, pos: f64, around: f64| {
            let base = color(pos, around);
            let h = band_h.clamp(0.0, 1.0) * H as f64;
            let p = peak_h.clamp(0.0, 1.0) * H as f64;
            let kick_glow = if pos < 0.25 { sound.kick * 0.22 } else { 0.0 };
            for row in 0..H {
                let fill = (h - row as f64).clamp(0.0, 1.0);
                let grad = 0.48 + 0.52 * (row as f64 / (H - 1) as f64);
                let y = H - 1 - row;
                if fill > 0.0 {
                    let g = fill * grad + if row == 0 { kick_glow } else { 0.0 };
                    put(pixels, x, y, base, g);
                } else if row == 0 && kick_glow > 0.01 {
                    put(pixels, x, y, base, kick_glow);
                }
            }
            if p > 0.2 && p > h + 0.35 {
                let py = H - 1 - (p.floor() as usize).min(H - 1);
                put(pixels, x, py, cap_tint(base), 0.95);
            }
        };

        let render_style = if style == MaxRandom {
            const CYCLE: [crate::settings::MusicDisplayStyle; 7] = [
                MaxWaveCenter,
                MaxBarsBottom,
                MaxBarsCenter,
                MaxFlame,
                MaxBricks,
                MaxPads,
                MaxFluid,
            ];
            CYCLE[((t / 20.0).floor().max(0.0) as usize) % CYCLE.len()]
        } else {
            style
        };
        let cycle_fade = if style == MaxRandom {
            let local = t.rem_euclid(20.0);
            smoothstep(0.0, 0.3, local) * smoothstep(0.0, 0.3, 20.0 - local)
        } else {
            1.0
        };

        match render_style {
            Bars | Title | Elapsed | Remaining => {
                // 12 чётких RGB-столбиков по центру экрана 25×16: столбцы 1, 3, ..., 23.
                for b in 0..BANDS {
                    let pos = (b as f64 + 0.5) / BANDS as f64;
                    draw_bar(&mut pixels, 1 + 2 * b, self.heights[b], self.peaks[b], pos, pos);
                }
            }
            MaxBarsBottom => {
                // Штатный пресет barsBottom: 25 столбиков снизу вверх шириной 1 px с плавным затуханием.
                for x in 0..W {
                    let pos = x as f64 / (W - 1) as f64;
                    let base = color(pos, pos);
                    let h = spline_sample(&self.heights, pos) * H as f64;
                    let p = sample(&self.peaks, pos) * H as f64;
                    for row in 0..H {
                        let fill = (h - row as f64).clamp(0.0, 1.0);
                        let fade = (1.0 - 0.2 * (row as f64 / (H - 1) as f64)).clamp(0.2, 1.0);
                        if fill > 0.0 {
                            put(&mut pixels, x, H - 1 - row, base, fill * fade);
                        }
                    }
                    if p > 0.3 && p > h + 0.4 {
                        let py = H - 1 - (p.floor() as usize).min(H - 1);
                        put(&mut pixels, x, py, cap_tint(base), 0.9);
                    }
                }
            }
            MaxBarsCenter => {
                // Штатный пресет barsCenter: 25 симметричных столбиков от середины экрана.
                let half = H as f64 * 0.5;
                for x in 0..W {
                    let pos = x as f64 / (W - 1) as f64;
                    let base = color(pos, pos);
                    let h = spline_sample(&self.heights, pos) * half;
                    let p = spline_sample(&self.peaks, pos) * half;
                    for d in 0..H / 2 {
                        let fill = (h - d as f64).clamp(0.0, 1.0);
                        let fade = (1.0 - 0.2 * (d as f64 / (half - 1.0))).clamp(0.2, 1.0);
                        if fill > 0.0 {
                            let g = fill * fade;
                            put(&mut pixels, x, H / 2 - 1 - d, base, g);
                            put(&mut pixels, x, H / 2 + d, base, g);
                        }
                    }
                    if p > 0.35 && p > h + 0.45 {
                        let pd = (p.floor() as usize).min(H / 2 - 1);
                        let tip = cap_tint(base);
                        put(&mut pixels, x, H / 2 - 1 - pd, tip, 0.85);
                        put(&mut pixels, x, H / 2 + pd, tip, 0.85);
                    }
                }
            }
            MaxWaveCenter => {
                // Штатный пресет waveCenter: непрерывная сплайн-волна от центра с мягким краем.
                let mid = (H as f64 - 1.0) * 0.5;
                let max_amp = H as f64 * 0.5;
                for x in 0..W {
                    let pos = x as f64 / (W - 1) as f64;
                    let band = spline_sample(&self.heights, pos);
                    let peak = spline_sample(&self.peaks, pos);
                    let shimmer = 0.92 + 0.08 * (pos * TAU * 2.0 - t * 3.4).sin();
                    let amp = (0.35 + (0.85 * band + 0.15 * peak) * (max_amp - 0.35) + sound.kick * 0.45)
                        .clamp(0.35, max_amp);
                    let base = color(pos, (pos + t * 0.06).rem_euclid(1.0));
                    for y in 0..H {
                        let dist = (y as f64 - mid).abs();
                        let cov = (amp + 0.5 - dist).clamp(0.0, 1.0);
                        if cov > 0.005 {
                            let frac = (dist / amp).clamp(0.0, 1.0);
                            let fade = 1.0 - 0.25 * frac * frac;
                            let core = if dist < 1.2 { cap_tint(base) } else { base };
                            put(&mut pixels, x, y, core, cov * fade * shimmer);
                        }
                    }
                }
            }
            MaxFlame => {
                // Штатный пресет flame: сплошные языки пламени снизу с горячим ядром и турбулентностью.
                for x in 0..W {
                    let pos = x as f64 / (W - 1) as f64;
                    let band = spline_sample(&self.heights, pos);
                    let peak = spline_sample(&self.peaks, pos);
                    let base = color(pos, (pos * 0.8 + t * 0.05).rem_euclid(1.0));
                    let flicker = 0.82
                        + 0.12 * (x as f64 * 0.85 - t * 6.5).sin()
                        + 0.06 * (x as f64 * 1.9 + t * 9.3).cos();
                    let h = ((0.1 + 0.9 * (0.78 * band + 0.22 * peak)) * H as f64 * flicker
                        + sound.kick * 1.1)
                        .clamp(0.0, H as f64);
                    for row in 0..H {
                        let y = H - 1 - row;
                        let height_frac = row as f64 / (H - 1) as f64;
                        let wave = 0.88 + 0.12 * (y as f64 * 0.7 - t * 8.0 + x as f64 * 0.5).sin();
                        let cov = (h - row as f64 + 0.4).clamp(0.0, 1.0);
                        if cov > 0.005 {
                            let intensity = cov * (1.0 - 0.55 * height_frac) * wave;
                            let heat = (1.0 - height_frac * 2.2).clamp(0.0, 1.0);
                            let col = [
                                (base[0] * (1.0 - heat * 0.45) + heat * 0.45).min(1.0),
                                (base[1] * (1.0 - heat * 0.35) + heat * 0.30).min(1.0),
                                (base[2] * (1.0 - heat * 0.50) + heat * 0.12).min(1.0),
                            ];
                            put(&mut pixels, x, y, col, intensity);
                        }
                    }
                }
            }
            MaxBricks => {
                // Штатный пресет bricksSmall: 8 столбцов кирпичиков 2×1 с зазором 1 px и пиком 0.75.
                const COLS: usize = 8;
                const LEVELS: usize = 8;
                for col in 0..COLS {
                    let pos = (col as f64 + 0.5) / COLS as f64;
                    let base = color(pos, pos);
                    let level = (spline_sample(&self.heights, pos) * LEVELS as f64).clamp(0.0, LEVELS as f64);
                    let peak_lvl = (sample(&self.peaks, pos) * LEVELS as f64).clamp(0.0, LEVELS as f64);
                    let x0 = 1 + col * 3;
                    for lvl in 0..LEVELS {
                        let y = H - 1 - lvl * 2;
                        let fill = (level - lvl as f64).clamp(0.0, 1.0);
                        let fade = (1.0 - 0.2 * (lvl as f64 / (LEVELS - 1) as f64)).clamp(0.2, 1.0);
                        if fill > 0.05 {
                            put(&mut pixels, x0, y, base, fill * fade);
                            put(&mut pixels, x0 + 1, y, base, fill * fade);
                        }
                    }
                    let peak_row = peak_lvl.floor() as usize;
                    if peak_lvl > 0.25 && peak_lvl > level + 0.3 && peak_row < LEVELS {
                        let py = H - 1 - peak_row * 2;
                        let tip = cap_tint(base);
                        put(&mut pixels, x0, py, tip, 0.75);
                        put(&mut pixels, x0 + 1, py, tip, 0.75);
                    }
                }
            }
            MaxPads => {
                // Штатный пресет pads: сетка 6×4 из пэдов 3×3 (шаг 4, отступ 2), гамма 0.5.
                const COLS: usize = 6;
                const ROWS: usize = 4;
                for col in 0..COLS {
                    let pos = (col as f64 + 0.5) / COLS as f64;
                    let b0 = self.heights[col * 2];
                    let b1 = self.heights[col * 2 + 1];
                    let energy = ((b0 + b1) * 0.5 * 1.15).clamp(0.0, 1.0);
                    let level = energy * ROWS as f64;
                    let base = color(pos, pos);
                    let cx = 2 + col * 4;
                    for r in 0..ROWS {
                        let fill = (level - r as f64).clamp(0.0, 1.0);
                        if fill <= 0.01 {
                            continue;
                        }
                        let g = fill.powf(0.5);
                        let cy = 2 + (ROWS - 1 - r) * 4;
                        for dy in -1isize..=1 {
                            for dx in -1isize..=1 {
                                let center_boost = if dx == 0 && dy == 0 { 1.0 } else { 0.82 };
                                put(
                                    &mut pixels,
                                    (cx as isize + dx) as usize,
                                    (cy as isize + dy) as usize,
                                    base,
                                    g * center_boost,
                                );
                            }
                        }
                    }
                }
            }
            MaxFluid => {
                // Штатный режим FluidSpectrogram: плавная 2D-поверхность жидкости со всплеском на басе.
                let bass = (self.heights[0] + self.heights[1] + self.heights[2]) / 3.0;
                let global = self.heights.iter().copied().fold(0.0, f64::max);
                if global > 0.01 || sound.kick > 0.02 {
                    for x in 0..W {
                        let pos = x as f64 / (W - 1) as f64;
                        let band = spline_sample(&self.heights, pos);
                        let swell = (pos * TAU * 1.4 - t * 2.4).sin() * (0.9 + 1.4 * bass)
                            + (pos * TAU * 2.8 + t * 3.1).cos() * 0.55;
                        let surface = (H as f64 - 1.5)
                            - (band * 10.5 + sound.kick * 2.2 + swell).clamp(0.0, H as f64 - 1.0);
                        let base = color(pos, (pos + t * 0.07).rem_euclid(1.0));
                        for y in 0..H {
                            let depth = y as f64 - surface;
                            if depth >= -0.9 {
                                let cov = ((depth + 0.9) / 0.9).clamp(0.0, 1.0);
                                let body = (0.38 + 0.62 * (1.0 - (depth / H as f64).clamp(0.0, 1.0))).clamp(0.0, 1.0);
                                let crest = (1.0 - (depth - 0.1).abs() / 1.15).max(0.0);
                                let col = if crest > 0.35 { cap_tint(base) } else { base };
                                put(&mut pixels, x, y, col, cov * (body * 0.72 + crest * 0.65).min(1.0));
                            }
                        }
                    }
                }
            }
            OrionSpectrum => {
                for x in 0..W {
                    let pos = x as f64 / (W - 1) as f64;
                    draw_bar(
                        &mut pixels,
                        x,
                        sample(&self.heights, pos),
                        sample(&self.peaks, pos),
                        pos,
                        pos,
                    );
                }
            }
            OrionColumns => {
                for x in (0..W).step_by(2) {
                    let pos = x as f64 / (W - 1) as f64;
                    draw_bar(
                        &mut pixels,
                        x,
                        sample(&self.heights, pos),
                        sample(&self.peaks, pos),
                        pos,
                        pos,
                    );
                }
            }
            OrionMirror => {
                let mid = (W / 2) as f64;
                for x in 0..W {
                    let pos = x.abs_diff(W / 2) as f64 / mid;
                    let around = x as f64 / (W - 1) as f64;
                    draw_bar(
                        &mut pixels,
                        x,
                        sample(&self.heights, pos),
                        sample(&self.peaks, pos),
                        pos,
                        around,
                    );
                }
            }
            OrionPulse => {
                for x in 0..W {
                    let pos = x as f64 / (W - 1) as f64;
                    let band = sample(&self.heights, pos);
                    let peak = sample(&self.peaks, pos);
                    let energy = (0.82 * band + 0.18 * peak).clamp(0.0, 1.0);
                    let width = 0.4 + 7.2 * energy.powf(0.75);
                    let base = color(pos, pos);
                    let shimmer = 0.85 + 0.15 * (x as f64 * 0.9 - t * 3.0).sin();
                    let active = (band.max(peak) * 2.8).clamp(0.0, 1.0);
                    for d in 0..H / 2 {
                        let g = active * shimmer * (1.0 - d as f64 / width).max(0.0).powf(0.8);
                        if g > 0.01 {
                            put(&mut pixels, x, H / 2 + d, base, g);
                            put(&mut pixels, x, H / 2 - 1 - d, base, g);
                        }
                    }
                }
            }
            OrionWave => {
                let strength = (self.heights.iter().copied().fold(0.0, f64::max) * 2.4).clamp(0.0, 1.0);
                if strength > 0.01 {
                    for x in 0..W {
                        let pos = x as f64 / (W - 1) as f64;
                        let band = sample(&self.heights, pos);
                        let peak = sample(&self.peaks, pos);
                        let energy = (0.78 * band + 0.22 * peak).clamp(0.0, 1.0);
                        let base = color(pos, (pos + t * 0.08).rem_euclid(1.0));
                        let axis = (H as f64 - 1.0) * 0.5 + 1.2 * (pos * TAU + t * 1.8).sin();
                        let amp = 0.7 + 6.2 * energy;
                        let wave_y = axis + (pos * TAU * 1.5 - t * 3.2).sin() * (1.0 + 3.0 * energy);
                        for y in 0..H {
                            let dy = (y as f64 - axis).abs();
                            let body = (1.0 - dy / amp).max(0.0).powf(1.2) * 0.55;
                            let crest = (1.0 - (y as f64 - wave_y).abs() / 1.4).max(0.0);
                            let col = if crest > 0.4 { cap_tint(base) } else { base };
                            let g = strength * (body + 0.85 * crest).min(1.0);
                            if g > 0.01 {
                                put(&mut pixels, x, y, col, g);
                            }
                        }
                    }
                }
            }
            MaxRandom | Eyes | Off => {}
        }
        if cycle_fade < 0.999 {
            for px in &mut pixels {
                *px = (f64::from(*px) * cycle_fade).round().clamp(0.0, 255.0) as u8;
            }
        }
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 0.02;

    fn lit(f: &ScreenPixels, x: usize, y: usize) -> u8 {
        f[(y * W + x) * 3]
    }

    fn on(f: &ScreenPixels, x: usize, y: usize) -> bool {
        lit(f, x, y) > 60
    }

    fn row(f: &ScreenPixels, y: usize) -> usize {
        (0..W).filter(|&x| on(f, x, y)).count()
    }

    fn rows(f: &ScreenPixels) -> usize {
        (0..H).filter(|&y| row(f, y) > 0).count()
    }

    /// Верхняя и нижняя зажжённая точка столбца.
    fn column(f: &ScreenPixels, x: usize) -> Option<(usize, usize)> {
        let lit = (0..H).filter(|&y| on(f, x, y)).collect::<Vec<_>>();
        Some((*lit.first()?, *lit.last()?))
    }

    /// Кадры эмоции с самого появления.
    fn play(face: &mut MaxFace, expr: Expression, seconds: f64, voice: Option<f64>) -> Vec<ScreenPixels> {
        (0..(seconds / DT) as usize).map(|_| face.render_screen(expr, DT, voice, 0.0, 255)).collect()
    }

    /// Поза, как она выглядит, когда глаза и голова уже встали.
    fn still(act: Act) -> ScreenPixels {
        let mut face = MaxFace::default();
        let expr = Expression::Mode(Mode::Listening);
        play(&mut face, expr, 0.5, None);
        face.play(Turn { act, at: 0.0, hold: 60.0, dir: 1.0 });
        face.blink_at = f64::MAX;
        (face.drift, face.lively) = (0.0, 0.0);
        play(&mut face, expr, 0.02, None).pop().unwrap()
    }

    #[test]
    fn at_rest_the_eyes_are_soft_and_round() {
        let f = still(Act::Plain);
        for y in 0..H {
            for x in 0..W {
                let eye = (3..12).contains(&y) && ((2..11).contains(&x) || (14..23).contains(&x));
                if !eye { assert_eq!(lit(&f, x, y), 0, "{x},{y}: свет мимо глаза"); }
                assert_eq!(lit(&f, x, y), lit(&f, W - 1 - x, y), "глаза одинаковые");
            }
        }
        // Угол пустой, край мягче середины.
        for (x, y) in [(2, 3), (10, 3), (2, 11), (10, 11)] { assert!(lit(&f, x, y) < 12, "угол {x},{y}: {}", lit(&f, x, y)); }
        assert!((60..200).contains(&lit(&f, 6, 3)) && lit(&f, 6, 7) == 255);
        assert_eq!((row(&f, 3), row(&f, 7)), (10, 18));
    }

    /// Формы сняты с настоящего EMO: улыбка снизу прямая, смех — дуги, злость клонится к носу, обида — от него.
    #[test]
    fn each_pose_has_the_shape_of_the_real_emo() {
        let (outer, middle, inner) = (3, 6, 9);
        let dome = still(Act::Dome);
        let of = |x| column(&dome, x).unwrap();
        assert!(of(outer).0 > of(middle).0 && of(inner).0 > of(middle).0 && of(outer).1 == of(inner).1);
        let smile = still(Act::Smile);
        assert!(column(&smile, middle).unwrap().1 < column(&smile, 2).unwrap().1, "у дуги внизу выемка");
        let angry = still(Act::Angry);
        assert!(column(&angry, inner).unwrap().0 >= column(&angry, outer).unwrap().0 + 2);
        let droop = still(Act::Droop);
        assert!(column(&droop, outer).unwrap().0 > column(&droop, inner).unwrap().0);
        let smug = still(Act::Smug);
        assert_eq!((rows(&smug), row(&smug, 6)), (4, 18), "веко прямое");
        assert_eq!(rows(&still(Act::Slit)), 1);
    }

    #[test]
    fn a_sad_face_sinks_and_sobs() {
        let mut face = MaxFace::default();
        play(&mut face, Expression::Mode(Mode::Listening), 0.5, None);
        let frames = play(&mut face, Expression::Mood(Mood::Sad), 3.4, None);
        let bottom = |f: &ScreenPixels| (0..H).rev().find(|&y| row(f, y) > 0).unwrap();
        assert!(bottom(&frames[120]) >= bottom(&frames[14]) + 2, "глаза не опустились");
        let sob: Vec<usize> = frames[142..166].iter().map(rows).collect();
        assert!(sob.windows(2).filter(|w| w[0] != w[1]).count() >= 6, "веки не дрожат: {sob:?}");
    }

    #[test]
    fn wakes_as_a_line_then_tall_bars_then_eyes() {
        let mut face = MaxFace::default();
        let frames = play(&mut face, Expression::Mode(Mode::Listening), 0.4, None);
        let line = frames.iter().position(|f| rows(f) == 1 && row(f, 7) >= 20).expect("черта");
        let bars = frames.iter().position(|f| rows(f) >= 13 && row(f, 7) <= 12).expect("столбики");
        let eyes = frames.iter().rposition(|f| rows(f) != 9).expect("глаза") + 1;
        assert!(line < bars && bars < eyes && eyes < frames.len(), "{line} {bars} {eyes}");
    }

    #[test]
    fn blink_flattens_the_eyes_into_one_wide_line_and_returns() {
        let mut face = MaxFace::default();
        let frames = play(&mut face, Expression::Mode(Mode::Listening), 12.0, None);
        let closed: Vec<usize> = (20..frames.len()).filter(|&i| rows(&frames[i]) == 1).collect();
        assert!(closed.len() >= 4, "за 12 секунд почти не моргнул: {closed:?}");
        for &i in &closed {
            let y = (0..H).find(|&y| row(&frames[i], y) > 0).unwrap();
            assert!(row(&frames[i], y) >= 18, "кадр {i}: черта короткая");
            assert!(frames[i..(i + 12).min(frames.len())].iter().any(|f| rows(f) >= 5) || i + 12 > frames.len(), "кадр {i}: глаза не открылись");
        }
        let share = closed.len() as f64 / frames.len() as f64;
        assert!(share < 0.08, "глаза закрыты слишком долго: {share:.3}");
    }

    #[test]
    fn a_new_emotion_opens_from_closed_eyes() {
        let mut face = MaxFace::default();
        play(&mut face, Expression::Mode(Mode::Listening), 0.6, None);
        let frames = play(&mut face, Expression::Mood(Mood::Surprised), 0.5, None);
        let closed = frames.iter().position(|f| rows(f) == 1).expect("глаза не сомкнулись");
        assert!(closed <= 5, "медленно: кадр {closed}");
        assert!(rows(frames.last().unwrap()) >= 11);
    }

    /// Пока Джарвис говорит и слушает, лицо меняется: улыбается, косится, наклоняет голову.
    #[test]
    fn a_talking_face_never_freezes() {
        for (mode, smiles) in [(Mode::Speaking, true), (Mode::Listening, false)] {
            let mut face = MaxFace::default();
            let mut seen = std::collections::HashSet::new();
            let mut longest = 0.0_f64;
            for _ in 0..(25.0 / DT) as usize {
                face.render_screen(Expression::Mode(mode), DT, Some(0.4), 0.0, 255);
                seen.insert(face.turn.act);
                longest = longest.max(face.clock - face.turn.at);
            }
            assert!(seen.len() >= 4 && longest < 3.2, "{mode:?}: {seen:?}, застыл на {longest:.1} с");
            assert!(!smiles || seen.contains(&Act::Dome) || seen.contains(&Act::Smile), "{seen:?}");
            assert!(!seen.contains(&Act::Angry) && !seen.contains(&Act::Droop), "без повода не злится и не грустит");
        }
    }

    /// 30.12.2026, Паша: «1 фпс анимации». Кадров было 60, а картинка между морганиями стояла.
    #[test]
    fn the_picture_moves_in_every_frame() {
        let mut all: Vec<Expression> = [Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Bluetooth].map(Expression::Mode).into();
        all.extend(Mood::ALL.map(Expression::Mood));
        for expr in all {
            let mut face = MaxFace::default();
            for _ in 0..60 { face.render_screen(expr, 1.0 / 60.0, None, 0.0, 255); }
            let (mut before, mut stood, mut longest, mut same) = (face.render_screen(expr, 1.0 / 60.0, None, 0.0, 255), 0, 0, 0);
            for _ in 0..1200 {
                let f = face.render_screen(expr, 1.0 / 60.0, None, 0.0, 255);
                stood = if f == before { stood + 1 } else { 0 };
                same += usize::from(stood > 0);
                longest = longest.max(stood);
                before = f;
            }
            assert!(longest <= 3 && same < 60, "{expr:?}: одинаковых кадров {same} из 1200, подряд {longest}");
        }
    }

    /// Медленное движение не идёт ступеньками: за кадр точка меняется понемногу.
    #[test]
    fn a_calm_face_floats_without_steps() {
        let mut face = MaxFace::default();
        let expr = Expression::Mode(Mode::Listening);
        play(&mut face, expr, 1.0, None);
        face.play(Turn { act: Act::Plain, at: 0.0, hold: 60.0, dir: 1.0 });
        face.blink_at = f64::MAX;
        let mut before = face.render_screen(expr, 1.0 / 60.0, None, 0.0, 255);
        for i in 0..600 {
            let f = face.render_screen(expr, 1.0 / 60.0, None, 0.0, 255);
            let jump = f.iter().zip(&before).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(jump <= 16, "кадр {i}: точка прыгнула на {jump}");
            before = f;
        }
    }

    /// Разговор закончен: глаза смыкаются, и только потом появляются часы.
    #[test]
    fn closing_never_mixes_the_eyes_with_the_clock() {
        let mut face = MaxFace::default();
        let eyes = play(&mut face, Expression::Mode(Mode::Listening), 0.5, None).pop().unwrap();
        let mut clock = [0u8; SCREEN_BYTES];
        for y in 2..14 { clock[(y * W + 12) * 3..][..3].fill(90); }
        let mut last = 20;
        for i in 0..=20 {
            let u = f64::from(i) / 20.0;
            let f: ScreenPixels = MaxFace::closing(&eyes, &clock, u).try_into().unwrap();
            let bright = (0..W * H).filter(|&p| f[p * 3] > 100).count();
            assert!(bright <= last * 8, "глаза снова выросли: {u}");
            if u < 0.55 { assert_eq!(lit(&f, 12, 2), 0, "часы раньше времени: {u}"); } else { assert_eq!(bright, 0, "глаза поверх часов: {u}"); }
            last = last.min(bright.div_ceil(8) + 1);
        }
        assert_eq!(MaxFace::closing(&eyes, &clock, 0.0), eyes);
        assert_eq!(rows(&MaxFace::closing(&eyes, &clock, 0.42).try_into().unwrap()), 1);
        assert_eq!(MaxFace::closing(&eyes, &clock, 1.0), clock);
    }

    #[test]
    fn speech_stretches_the_eyes() {
        let height = |v| {
            let mut face = MaxFace::default();
            rows(play(&mut face, Expression::Mode(Mode::Speaking), 0.6, Some(v)).last().unwrap())
        };
        assert!(height(1.0) >= height(0.0) + 2, "{} {}", height(1.0), height(0.0));
    }

    #[test]
    fn every_expression_differs_moves_and_stays_on_the_screen() {
        let mut all: Vec<Expression> = [Mode::Listening, Mode::Thinking, Mode::Speaking, Mode::Alarm, Mode::Error, Mode::Bluetooth]
            .map(Expression::Mode).into();
        all.extend(Mood::ALL.map(Expression::Mood));
        let mut seen = std::collections::HashSet::new();
        for expr in all {
            let mut face = MaxFace::default();
            let frames: Vec<ScreenPixels> =
                (0..500).map(|i| face.render_screen(expr, DT, Some(0.5 + 0.5 * (i as f64 * 0.7).sin()), 0.2, 200)).collect();
            assert!(seen.insert(frames[45]), "{expr:?}: такое лицо уже есть");
            assert!(frames.iter().flatten().all(|&v| v <= 200), "{expr:?}: ярче заданного");
            assert!(frames.windows(2).any(|w| w[0] != w[1]), "{expr:?}: застыл");
            for (i, f) in frames.iter().enumerate() {
                assert!(f.iter().any(|&v| v > 60), "{expr:?}, кадр {i}: пусто");
                if rows(f) > 4 {
                    assert!((0..H).all(|y| lit(f, 0, y) < 40 && lit(f, W - 1, y) < 40), "{expr:?}, кадр {i}: глаз обрезан");
                }
            }
            let ring = face.render_ring(expr, 0.8, [0.0, 0.78, 1.0], 0.3, 0.65, None);
            assert!(ring.iter().flatten().all(|v| (0.0..=1.0).contains(v)));
            assert!(ring.iter().flatten().any(|&v| v > 0.05), "{expr:?}: кольцо тёмное");
        }
    }

    #[test]
    fn music_eyes_dance_to_beats_and_switch_poses() {
        use crate::music_meter::{BANDS, Sound};
        let silent = Sound { dt: DT, ..Sound::default() };
        let beat = Sound {
            bands: [0.9; BANDS],
            peaks: [0.95; BANDS],
            kick: 0.95,
            hats: 0.8,
            loud: 0.85,
            tone: 0.5,
            beat: true,
            dt: DT,
        };
        let mut face_calm = MaxFace::default();
        let mut face_beat = MaxFace::default();
        for _ in 0..30 {
            face_calm.render_music_eyes(DT, &silent, 255);
            face_beat.render_music_eyes(DT, &silent, 255);
        }
        let calm_frame = face_calm.render_music_eyes(DT, &silent, 255);
        let beat_frame = face_beat.render_music_eyes(DT, &beat, 255);
        assert_ne!(calm_frame, beat_frame, "music eyes must react on beat");
        let mut seen = std::collections::HashSet::new();
        for i in 0..100 {
            let s = if i % 6 == 0 { &beat } else { &silent };
            face_beat.render_music_eyes(DT, s, 255);
            seen.insert(face_beat.turn.act);
            if let Some(n) = face_beat.next {
                seen.insert(n.act);
            }
        }
        assert!(seen.len() >= 2, "music eyes should transition poses across beats: {seen:?}");
    }

    #[test]
    fn mood_emotions_pulse_to_music_beats() {
        use crate::music_meter::{BANDS, Sound};
        let silent = Sound { dt: DT, ..Sound::default() };
        let beat = Sound {
            bands: [0.95; BANDS],
            peaks: [0.95; BANDS],
            kick: 0.95,
            hats: 0.5,
            loud: 0.9,
            tone: 0.5,
            beat: true,
            dt: DT,
        };
        for mood in [Mood::Happy, Mood::Love] {
            let expr = Expression::Mood(mood);
            let mut f_silent = MaxFace::default();
            let mut f_music = MaxFace::default();
            for _ in 0..30 {
                f_silent.render_screen_with_music(expr, DT, None, 0.0, None, 255);
                f_music.render_screen_with_music(expr, DT, None, 0.0, Some(&silent), 255);
            }
            let a = f_silent.render_screen_with_music(expr, DT, None, 0.0, None, 255);
            let b = f_music.render_screen_with_music(expr, DT, None, 0.0, Some(&beat), 255);
            assert_ne!(a, b, "{mood:?} must dance to music beat");
            let r_silent = f_silent.render_ring_with_beat(expr, 0.8, [1.0, 0.5, 0.2], 0.0, 0.0, None, 0.0);
            let r_beat = f_music.render_ring_with_beat(expr, 0.8, [1.0, 0.5, 0.2], 0.0, 0.0, None, 0.95);
            assert_ne!(r_silent, r_beat, "{mood:?} ring must pulse to music beat");
        }
    }
}
