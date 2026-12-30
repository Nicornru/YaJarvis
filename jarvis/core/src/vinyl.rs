//! Винил-режим: кольцо колонки работает как мягкий DJ-джог. Крутят по часовой — музыка плавно
//! ускоряется, против часовой — плавно замедляется вплоть до остановки (без отката назад),
//! отпустили — пластинка плавно возвращается к обычной скорости.
//!
//! `Deck` стоит в потоке музыки всегда. Пока кольцо не трогали, он отдаёт звук отсчёт в отсчёт.
//! Кольцо слушаем только в самом режиме и забираем себе целиком: иначе оно заодно меняло бы громкость.

use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

const RATE: f64 = 48_000.0;
/// Сколько музыки помним за спиной: дальше назад не отмотать.
const KEEP: usize = 30 * RATE as usize;
/// Столько отдаём за раз под рукой: 5 мс, чтобы звук сразу шёл за кольцом.
const BLOCK: usize = 240;
/// Кусок без руки: кадр mp3 проходит целиком, как без пластинки.
const WHOLE: usize = 4 * 1152;
/// Кольцо замерло — рука ещё держит выбранную скорость, потом отпускает.
const HOLD: f64 = 0.28 * RATE;
/// Раскрутка после замедления (момент мотора), постоянная времени.
const SPIN_UP: f64 = 0.16 * RATE;
/// Плавный возврат скорости после ускорения.
const COAST_DOWN: f64 = 0.12 * RATE;
/// Скорость сглажена, чтобы каждый щелчок кольца переходил мягко и без ступенек.
const INERTIA: f64 = 0.025 * RATE;
/// На сколько меняется скорость за один щелчок кольца (мягкий DJ-джог: ~2.5% за импульс).
const CLICK_SPEED: f64 = 0.025;
/// Назад музыка не откатывается: минимум — полная остановка.
const MIN_SPEED: f64 = 0.0;
/// Потолок ускорения: укладывается в запас буфера вперёд.
const MAX_SPEED: f64 = 2.2;
/// Шорох иглы под рукой.
const NEEDLE: f32 = 0.026;
/// Плавный вход/выход аналоговой окраски винила (~30 мс), без щелчков.
const ENV_STEP: f32 = 1.0 / (0.03 * RATE as f32);

pub type Frame = (f32, f32);

/// Снимок состояния пластинки для экрана и кольца.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Visual {
    pub turn: f64,
    pub speed: f64,
    pub touched: bool,
    pub fade: f64,
}

impl Visual {
    pub const fn steady(turn: f64) -> Self {
        Self { turn, speed: 1.0, touched: false, fade: 1.0 }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Platter {
    /// Крутится сама, скорость ровно единица.
    Free,
    /// Рука подкручивает или притормаживает пластинку (`goal_speed` в `0.0..=MAX_SPEED`).
    Jog,
    /// Руку убрали: плавный возврат к обычной скорости `1.0x`.
    Return,
}

pub struct Deck {
    music: VecDeque<Frame>,
    head: f64,
    platter: Platter,
    speed: f64,
    /// Целевая скорость, заданная кольцом (никогда не отрицательная).
    goal_speed: f64,
    since_step: f64,
    noise: u32,
    hiss: (f32, f32),
    /// Аналоговый фильтр при торможении/разгоне, акцент середины и мягкий треск.
    lp: (f32, f32),
    bp_fast: (f32, f32),
    bp_slow: (f32, f32),
    crackle_env: f32,
    crackle_sign: f32,
    active: bool,
    active_env: f32,
    keep: usize,
    /// Сколько музыки уже забыто: вместе с `head` даёт место на пластинке.
    forgotten: f64,
}

impl Deck {
    /// `remembers` — у колонки есть кольцо. Остальным хранить прошлое незачем.
    pub fn new(remembers: bool) -> Self {
        Self {
            music: VecDeque::new(),
            head: 0.0,
            platter: Platter::Free,
            speed: 1.0,
            goal_speed: 1.0,
            since_step: 0.0,
            noise: 0x9e37_79b9,
            hiss: (0.0, 0.0),
            lp: (0.0, 0.0),
            bp_fast: (0.0, 0.0),
            bp_slow: (0.0, 0.0),
            crackle_env: 0.0,
            crackle_sign: 1.0,
            active: false,
            active_env: 0.0,
            keep: if remembers { KEEP } else { 0 },
            forgotten: 0.0,
        }
    }

    pub fn set_active(&mut self, active: bool) {
        if self.keep > 0 {
            self.active = active;
        }
    }

    pub fn is_colored(&self) -> bool {
        self.active || self.active_env > 0.0
    }

    pub fn advance_passthrough(&mut self, frames: usize) {
        self.head = (self.head + frames as f64).min(self.music.len() as f64);
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn push(&mut self, music: &[Frame]) {
        let old = (self.head as usize).saturating_sub(self.keep).min(self.music.len());
        if old > 0 {
            self.music.drain(..old);
            self.head -= old as f64;
            self.forgotten += old as f64;
        }
        self.music.extend(music);
    }

    /// На сколько звук отстал от уже полученной музыки, в секундах.
    pub fn behind(&self) -> f64 {
        (self.music.len() as f64 - self.head).max(0.0) / RATE
    }

    /// Место на пластинке, в секундах музыки.
    pub fn place(&self) -> f64 {
        (self.forgotten + self.head) / RATE
    }

    /// Рука на пластинке: звук должен идти за ней без запаса.
    pub fn touched(&self) -> bool {
        self.platter != Platter::Free
    }

    /// `seconds` — поворот кольца в секундах шага (знак задаёт ускорение или замедление).
    pub fn turn(&mut self, seconds: f64) {
        if !seconds.is_finite() || seconds == 0.0 || self.keep == 0 {
            return;
        }
        let clicks = seconds / STEP;
        let base = match self.platter {
            Platter::Jog => self.goal_speed,
            Platter::Free => 1.0,
            Platter::Return => self.speed,
        };
        self.goal_speed = (base + clicks * CLICK_SPEED).clamp(MIN_SPEED, MAX_SPEED);
        self.platter = Platter::Jog;
        self.since_step = 0.0;
    }

    /// Следующий кусок звука. Пусто — нужна новая музыка.
    pub fn play(&mut self, out: &mut Vec<Frame>) -> bool {
        out.clear();
        if self.platter == Platter::Free && !self.active && self.active_env <= 0.0 {
            let from = self.head as usize;
            let to = self.music.len().min(from + WHOLE);
            out.extend(self.music.range(from..to));
            self.head = to as f64;
            return !out.is_empty();
        }
        for _ in 0..BLOCK {
            let Some(frame) = self.step() else { break };
            out.push(frame);
        }
        !out.is_empty()
    }

    fn step_env(&mut self) {
        let goal = if self.active { 1.0 } else { 0.0 };
        if self.active_env < goal {
            self.active_env = (self.active_env + ENV_STEP).min(1.0);
        } else if self.active_env > goal {
            self.active_env = (self.active_env - ENV_STEP).max(0.0);
        }
    }

    fn soft_clip(x: f32) -> f32 {
        let ax = x.abs();
        if ax <= 0.82 {
            x
        } else {
            let over = (ax - 0.82) / 0.18;
            x.signum() * (0.82 + 0.18 * over / (1.0 + over))
        }
    }

    fn next_rand(&mut self) -> f32 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        self.noise as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    fn crackle(&mut self) -> f32 {
        // ~2.5 лёгких щелчка пыли в секунду + еле слышная тёплая канавка.
        if (self.noise & 0xFFFF) < 4 {
            let mag = 0.010 + (self.next_rand().abs() * 0.014);
            self.crackle_env = mag;
            self.crackle_sign = if (self.noise & 1) == 0 { 1.0 } else { -1.0 };
        }
        let pop = self.crackle_env * self.crackle_sign;
        self.crackle_env *= 0.86;
        if self.crackle_env < 1e-5 {
            self.crackle_env = 0.0;
        }
        let groove = self.needle() * 0.0022;
        pop + groove
    }

    fn step(&mut self) -> Option<Frame> {
        self.step_env();
        if self.platter == Platter::Free {
            let idx = self.head as usize;
            if idx >= self.music.len() {
                return None;
            }
            let mut frame = self.music[idx];
            self.head = (idx + 1) as f64;
            if self.active_env > 0.0005 {
                let texture = self.crackle() * self.active_env;
                frame.0 = Self::soft_clip(frame.0 + texture);
                frame.1 = Self::soft_clip(frame.1 + texture);
                self.lp = frame;
            }
            return Some(frame);
        }

        let (goal, inertia) = match self.platter {
            Platter::Jog => (self.goal_speed, INERTIA),
            Platter::Return if self.speed > 1.0 => (1.0, COAST_DOWN),
            Platter::Return => (1.0, SPIN_UP),
            Platter::Free => unreachable!(),
        };
        let speed = (self.speed + (goal - self.speed) / inertia).clamp(MIN_SPEED, MAX_SPEED);
        // Дальше полученной музыки не уехать: ждём, пока поток принесёт ещё.
        if self.head + speed + 3.0 >= self.music.len() as f64 {
            return None;
        }
        self.speed = speed;
        let next = self.head + speed;
        let mut frame = self.sample(self.head, next);
        self.head = next;
        let drag = speed;

        // Динамический тёплый фильтр: при торможении к нулю верх мягко темнеет, как на ленте/виниле.
        let lp_alpha = if drag < 0.94 {
            (0.14 + 0.86 * (drag / 0.94)).clamp(0.14, 1.0) as f32
        } else {
            1.0
        };
        self.lp.0 += (frame.0 - self.lp.0) * lp_alpha;
        self.lp.1 += (frame.1 - self.lp.1) * lp_alpha;
        frame = self.lp;

        // Лёгкий акцент середины при заметном ускорении или замедлении.
        let bend_amt = (speed - 1.0).abs();
        if bend_amt > 0.25 {
            self.bp_fast.0 += (frame.0 - self.bp_fast.0) * 0.34;
            self.bp_fast.1 += (frame.1 - self.bp_fast.1) * 0.34;
            self.bp_slow.0 += (frame.0 - self.bp_slow.0) * 0.12;
            self.bp_slow.1 += (frame.1 - self.bp_slow.1) * 0.12;
            let k = ((bend_amt - 0.25) / 1.6).clamp(0.0, 1.0) as f32 * 0.22;
            frame.0 += (self.bp_fast.0 - self.bp_slow.0) * k;
            frame.1 += (self.bp_fast.1 - self.bp_slow.1) * k;
        }

        // Головка отдаёт звук по скорости канавки: на 0.5x остаётся плотным, к 0.0x чисто уходит в тишину.
        let level = if drag < 0.03 {
            (drag / 0.03) * 0.03_f64.powf(0.35)
        } else {
            drag.powf(0.35)
        }
        .min(1.0) as f32;
        frame.0 *= level;
        frame.1 *= level;

        if self.active_env > 0.0005 {
            let tex = self.crackle() * self.active_env * (speed / 0.15).clamp(0.0, 1.0) as f32;
            frame.0 += tex;
            frame.1 += tex;
        }

        if self.platter == Platter::Jog {
            let scrape = ((speed - 1.0).abs() * speed.min(1.0)).min(2.0) as f32 * (NEEDLE * 0.65);
            let hiss = self.needle() * scrape;
            frame.0 += hiss;
            frame.1 += hiss;
            self.since_step += 1.0;
            if self.since_step > HOLD {
                self.platter = Platter::Return;
            }
        } else if (self.speed - 1.0).abs() < 0.002 {
            self.platter = Platter::Free;
            self.speed = 1.0;
            self.goal_speed = 1.0;
            self.head = self.head.round();
        }
        frame.0 = Self::soft_clip(frame.0);
        frame.1 = Self::soft_clip(frame.1);
        Some(frame)
    }

    /// Звук между двумя положениями иглы. Быстрее обычного — среднее по пройденной канавке,
    /// иначе верх сворачивается в свист.
    fn sample(&self, from: f64, to: f64) -> Frame {
        let taps = (to - from).abs().ceil().clamp(1.0, MAX_SPEED.ceil()) as usize;
        let mut sum = (0.0, 0.0);
        for tap in 0..taps {
            let frame = self.at(from + (to - from) * tap as f64 / taps as f64);
            sum = (sum.0 + frame.0, sum.1 + frame.1);
        }
        (sum.0 / taps as f32, sum.1 / taps as f32)
    }

    fn at(&self, pos: f64) -> Frame {
        let index = pos.floor();
        let t = (pos - index) as f32;
        let get = |shift: isize| {
            let i = (index as isize + shift).clamp(0, self.music.len() as isize - 1);
            self.music[i as usize]
        };
        let curve = |a: f32, b: f32, c: f32, d: f32| {
            b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
        };
        let (a, b, c, d) = (get(-1), get(0), get(1), get(2));
        (curve(a.0, b.0, c.0, d.0), curve(a.1, b.1, c.1, d.1))
    }

    fn needle(&mut self) -> f32 {
        let white = self.next_rand();
        self.hiss.0 += (white - self.hiss.0) * 0.45;
        self.hiss.1 += (self.hiss.0 - self.hiss.1) * 0.08;
        self.hiss.0 - self.hiss.1
    }
}

/// Режим включён: сколько музыки в одном щелчке кольца и когда выключиться самому.
struct Mode {
    generation: u64,
    step: f64,
    idle: Duration,
    last: Instant,
    turned: f64,
}

static MODE: Mutex<Option<Mode>> = Mutex::new(None);
static SHOW: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Кого разбудить, когда режим включился: рисунок пластинки.
pub fn on_start(show: impl Fn() + Send + Sync + 'static) {
    let _ = SHOW.set(Box::new(show));
}

fn mode() -> MutexGuard<'static, Option<Mode>> {
    MODE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Оборот пластинки 33⅓ длится 1,8 с.
const TURN: f64 = 1.8;
/// У кольца Макса 24 щелчка на оборот.
pub const STEP: f64 = TURN / 24.0;
pub const IDLE: Duration = Duration::from_secs(5);

pub fn active() -> bool {
    mode().is_some()
}

/// Когда и на каком месте музыка шла через пластинку в последний раз: `(время, место, скорость, касание)`.
static PLACE: Mutex<Option<(Instant, f64, f64, bool)>> = Mutex::new(None);

fn place() -> Option<(f64, f64, bool)> {
    PLACE.lock().unwrap_or_else(|e| e.into_inner())
        .filter(|(at, _, _, _)| at.elapsed() < Duration::from_secs(1))
        .map(|(_, place, speed, touched)| (place, speed, touched))
}

/// Поток музыки синхронизирует пластинку: возвращает `(включён, поворот_в_секундах)`.
pub fn sync_deck(place: f64, speed: f64, touched: bool) -> (bool, f64) {
    *PLACE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), place, speed, touched));
    mode().as_mut().map_or((false, 0.0), |mode| (true, std::mem::take(&mut mode.turned)))
}

/// Поток музыки говорит, где он на пластинке, и забирает поворот кольца.
pub fn take_turn(place: f64) -> f64 {
    sync_deck(place, 1.0, false).1
}

/// Играет ли музыка, которую можно крутить: та, что идёт через Джарвиса.
pub fn has_music() -> bool {
    place().is_some()
}

/// Состояние пластинки для экрана и кольца. `None` — режим выключен.
pub fn visual() -> Option<Visual> {
    let fade = {
        let g = mode();
        let m = g.as_ref()?;
        let left = m.idle.saturating_sub(m.last.elapsed()).as_secs_f64();
        if left < 1.2 {
            (0.35 + 0.65 * (left / 1.2)).clamp(0.35, 1.0)
        } else {
            1.0
        }
    };
    let (pos, speed, touched) = place().unwrap_or((0.0, 1.0, false));
    Some(Visual {
        turn: (pos / TURN).rem_euclid(1.0),
        speed,
        touched,
        fade,
    })
}

/// Поворот пластинки для экрана и кольца, в оборотах. `None` — режим выключен.
pub fn rotation() -> Option<f64> {
    visual().map(|v| v.turn)
}

fn turned(generation: u64, clicks: i32, now: Instant) {
    if let Some(mode) = mode().as_mut().filter(|mode| mode.generation == generation) {
        mode.turned += f64::from(clicks) * mode.step;
        mode.last = now;
    }
}

/// Пока идёт разговор, музыка приглушена и крутить рано: срок считаем с его конца.
pub fn talking(now: Instant) {
    if let Some(mode) = mode().as_mut() {
        mode.last = now;
    }
}

fn expired(generation: u64, now: Instant) -> bool {
    mode().as_ref().is_none_or(|mode| {
        mode.generation != generation || now.saturating_duration_since(mode.last) >= mode.idle
    })
}

pub fn stop() -> bool {
    mode().take().is_some()
}

pub fn supported() -> bool {
    crate::hardware::station_model().id == "max"
}

/// `KEY_PAGEUP`/`KEY_VOLUMEUP` и `KEY_PAGEDOWN`/`KEY_VOLUMEDOWN` — щелчок кольца вправо и влево.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn clicks(kind: u16, code: u16, value: i32) -> i32 {
    match (kind, code, value) {
        (1, 104 | 115, 1 | 2) => 1,
        (1, 109 | 114, 1 | 2) => -1,
        (2, 7 | 8, v) if v != 0 => v.signum(),
        _ => 0,
    }
}

/// Включает режим. `step` — секунд музыки в одном щелчке, `idle` — выключиться, если кольцо не крутят.
pub fn start(step: f64, idle: Duration) -> Result<(), String> {
    if !supported() {
        return Err("винил-режим работает на колонках с поворотным кольцом".into());
    }
    #[cfg(target_os = "linux")]
    {
        let ring = ring::Ring::open()?;
        let generation = engage(step, idle, Instant::now());
        std::thread::Builder::new()
            .name("vinyl-ring".into())
            .stack_size(128 * 1024)
            .spawn(move || ring.follow(generation))
            .map_err(|e| {
                stop();
                format!("винил-режим: {e}")
            })?;
        if let Some(show) = SHOW.get() {
            show();
        }
        log::info!("Винил-режим включён");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = engage(step, idle, Instant::now());
    Ok(())
}

fn engage(step: f64, idle: Duration, now: Instant) -> u64 {
    let mut mode = mode();
    let generation = mode.as_ref().map_or(1, |mode| mode.generation + 1);
    *mode = Some(Mode {
        generation,
        step: step.clamp(0.01, 1.0),
        idle: idle.clamp(Duration::from_secs(3), Duration::from_secs(600)),
        last: now,
        turned: 0.0,
    });
    generation
}

#[cfg(target_os = "linux")]
mod ring {
    use super::*;
    use std::{
        fs::{File, OpenOptions},
        io::Read,
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    };

    pub struct Ring(File);

    impl Ring {
        /// Кольцо наше, пока открыт файл: закроется он при любом исходе, и громкость вернётся Алисе.
        pub fn open() -> Result<Self, String> {
            let found = (0..16).find(|n| {
                std::fs::read_to_string(format!("/sys/class/input/event{n}/device/name"))
                    .is_ok_and(|name| name.trim() == "rotary-volume")
            });
            let n = found.ok_or("поворотное кольцо не найдено")?;
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(format!("/dev/input/event{n}"))
                .map_err(|e| format!("поворотное кольцо: {e}"))?;
            const EVIOCGRAB: u32 = 0x4004_4590;
            if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB as _, 1usize as *const libc::c_void) } != 0 {
                return Err(format!("поворотное кольцо занято: {}", std::io::Error::last_os_error()));
            }
            Ok(Self(file))
        }

        pub fn follow(mut self, generation: u64) {
            const SIZE: usize = 2 * std::mem::size_of::<std::ffi::c_long>() + 8;
            let mut buf = [0u8; SIZE * 32];
            let mut total_clicks: u64 = 0;
            let mut logged_first = false;
            while !expired(generation, Instant::now()) {
                let mut poll = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                if unsafe { libc::poll(&mut poll, 1, 200) } <= 0 {
                    continue;
                }
                let mut sum = 0i32;
                loop {
                    match self.0.read(&mut buf) {
                        Ok(0) => {
                            let mut mode = mode();
                            if mode.as_ref().is_some_and(|mode| mode.generation == generation) {
                                *mode = None;
                            }
                            drop(mode);
                            log::info!("Винил-режим выключен, кольцо снова меняет громкость (щелчков: {total_clicks})");
                            return;
                        }
                        Ok(n) => {
                            sum += buf[..n - n % SIZE]
                                .chunks_exact(SIZE)
                                .map(|event| {
                                    let event = &event[SIZE - 8..];
                                    clicks(
                                        u16::from_le_bytes([event[0], event[1]]),
                                        u16::from_le_bytes([event[2], event[3]]),
                                        i32::from_le_bytes([event[4], event[5], event[6], event[7]]),
                                    )
                                })
                                .sum::<i32>();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            log::warn!("винил-режим: чтение кольца завершилось: {e}");
                            let mut mode = mode();
                            if mode.as_ref().is_some_and(|mode| mode.generation == generation) {
                                *mode = None;
                            }
                            drop(mode);
                            log::info!("Винил-режим выключен, кольцо снова меняет громкость (щелчков: {total_clicks})");
                            return;
                        }
                    }
                }
                if sum != 0 {
                    total_clicks += sum.unsigned_abs() as u64;
                    if !logged_first {
                        logged_first = true;
                        log::info!("Винил-режим: кольцо крутится ({sum:+})");
                    }
                    turned(generation, sum, Instant::now());
                }
            }
            let mut mode = mode();
            if mode.as_ref().is_some_and(|mode| mode.generation == generation) {
                *mode = None;
            }
            drop(mode);
            log::info!("Винил-режим выключен, кольцо снова меняет громкость (щелчков: {total_clicks})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(from: usize, len: usize) -> Vec<Frame> {
        (from..from + len).map(|i| {
            let v = (i as f32 * 220.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5;
            (v, -v)
        }).collect()
    }

    /// Музыка, по которой видно место: растёт вместе с номером отсчёта.
    fn ramp(from: usize, len: usize) -> Vec<Frame> {
        (from..from + len).map(|i| (i as f32 / 1e6, 0.0)).collect()
    }

    /// Играет `seconds`, подкладывая музыку по кадру mp3. `turn` — поворот на этом блоке.
    fn run(deck: &mut Deck, at: &mut usize, seconds: f64, make: fn(usize, usize) -> Vec<Frame>,
        mut turn: impl FnMut(f64) -> f64) -> Vec<Frame> {
        let (mut all, mut out) = (Vec::new(), Vec::new());
        while (all.len() as f64) < seconds * RATE {
            deck.turn(turn(all.len() as f64 / RATE));
            if deck.play(&mut out) {
                all.extend_from_slice(&out);
            } else {
                deck.push(&make(*at, 1152));
                *at += 1152;
            }
        }
        all
    }

    #[test]
    fn untouched_music_passes_sample_for_sample() {
        for remembers in [false, true] {
            let mut deck = Deck::new(remembers);
            let mut at = 0;
            let heard = run(&mut deck, &mut at, 3.0, tone, |_| 0.0);
            assert_eq!(heard, tone(0, heard.len()));
            assert_eq!(deck.behind(), 0.0);
        }
    }

    #[test]
    fn a_speaker_without_a_ring_keeps_no_past_and_ignores_turns() {
        let mut deck = Deck::new(false);
        let mut at = 0;
        let heard = run(&mut deck, &mut at, 2.0, tone, |_| -0.1);
        assert_eq!(heard, tone(0, heard.len()));
        assert!(deck.music.len() <= 2 * 1152, "{}", deck.music.len());
    }

    #[test]
    fn past_is_limited() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 40.0, tone, |_| 0.0);
        assert!(deck.music.len() <= KEEP + 2 * 1152);
    }

    /// Против часовой пластинка только плавно замедляется, никогда не откатывая назад.
    #[test]
    fn turning_back_slows_down_without_reversing() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 1.5, ramp, |_| 0.0);
        for _ in 0..80 {
            deck.push(&ramp(at, 1152));
            at += 1152;
        }
        let mut prev_place = deck.place();
        let mut out = Vec::new();
        deck.turn(-STEP);
        for _ in 0..32 {
            assert!(deck.play(&mut out));
            assert!(deck.speed() >= 0.0, "скорость не должна быть отрицательной: {}", deck.speed());
            let now_place = deck.place();
            assert!(now_place >= prev_place, "назад не откатывается: {prev_place} -> {now_place}");
            prev_place = now_place;
        }
        assert!(
            (0.96..0.99).contains(&deck.speed()),
            "1 щелчок против часовой должен мягко замедлять: {}",
            deck.speed()
        );
        assert!(deck.touched());

        for _ in 0..19 {
            deck.turn(-STEP);
        }
        for _ in 0..32 {
            assert!(deck.play(&mut out));
            assert!(deck.speed() >= 0.0);
            let now_place = deck.place();
            assert!(now_place >= prev_place);
            prev_place = now_place;
        }
        assert!(
            (0.45..0.55).contains(&deck.speed()),
            "20 щелчков против часовой: {}",
            deck.speed()
        );

        for _ in 0..25 {
            deck.turn(-STEP);
        }
        for _ in 0..32 {
            assert!(deck.play(&mut out));
            assert!(deck.speed() >= 0.0);
            let now_place = deck.place();
            assert!(now_place >= prev_place);
            prev_place = now_place;
        }
        assert!(
            deck.speed() < 0.05,
            "45 щелчков против часовой должны тормозить почти до нуля: {}",
            deck.speed()
        );
    }

    #[test]
    fn turning_forward_gently_speeds_up_with_lower_sensitivity() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 1.0, tone, |_| 0.0);
        for _ in 0..250 {
            deck.push(&tone(at, 1152));
            at += 1152;
        }
        let mut out = Vec::new();
        deck.turn(STEP);
        let mut max_one = 1.0f64;
        for _ in 0..32 {
            assert!(deck.play(&mut out));
            max_one = max_one.max(deck.speed());
        }
        assert!(
            (1.015..1.035).contains(&max_one),
            "1 щелчок по часовой должен очень мягко ускорять: {max_one}"
        );

        for _ in 0..19 {
            deck.turn(STEP);
        }
        let mut max_twenty = max_one;
        for _ in 0..32 {
            assert!(deck.play(&mut out));
            max_twenty = max_twenty.max(deck.speed());
        }
        assert!(
            (1.45..1.55).contains(&max_twenty),
            "20 щелчков по часовой: {max_twenty}"
        );

        for _ in 0..40 {
            deck.turn(STEP);
        }
        for _ in 0..32 {
            assert!(deck.play(&mut out));
        }
        assert!(
            deck.speed() <= MAX_SPEED + 1e-6 && deck.speed() > MAX_SPEED - 0.05,
            "потолок ускорения: {}",
            deck.speed()
        );
    }

    #[test]
    fn forward_nudge_speeds_up_without_braking_to_silence() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 1.5, tone, |_| 0.0);
        for _ in 0..80 {
            deck.push(&tone(at, 1152));
            at += 1152;
        }
        for _ in 0..12 {
            deck.turn(STEP);
        }
        let mut max_speed = 1.0f64;
        let mut min_speed = 1.0f64;
        let mut out = Vec::new();
        for _ in 0..240 {
            deck.play(&mut out);
            max_speed = max_speed.max(deck.speed());
            min_speed = min_speed.min(deck.speed());
            if deck.behind() < 0.8 {
                deck.push(&tone(at, 1152));
                at += 1152;
            }
        }
        assert!(max_speed > 1.24, "подкрутка вперёд должна ускорять: max={max_speed}");
        assert!(min_speed >= 0.99, "подкрутка вперёд не должна тормозить в тишину: min={min_speed}");
        assert!((deck.speed() - 1.0).abs() < 0.05, "должна плавно вернуться к 1.0x: end={}", deck.speed());
    }

    #[test]
    fn active_vinyl_uses_low_latency_blocks_and_publishes_visual() {
        let mut deck = Deck::new(true);
        deck.push(&tone(0, 4 * 1152));
        deck.set_active(true);
        let mut out = Vec::new();
        assert!(deck.play(&mut out));
        assert_eq!(out.len(), BLOCK);
        let now = Instant::now();
        let generation = engage(STEP, IDLE, now);
        let (on, _) = sync_deck(0.45, 0.55, true);
        assert!(on);
        let vis = visual().unwrap();
        assert!((vis.turn - 0.25).abs() < 1e-9);
        assert_eq!(vis.speed, 0.55);
        assert!(vis.touched);
        assert!((0.35..=1.0).contains(&vis.fade));
        let _ = generation;
        stop();
    }

    #[test]
    fn braked_record_goes_silent_then_spins_up_and_goes_on_from_there() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 3.0, tone, |_| 0.0);
        let place_before = deck.place();
        for _ in 0..45 {
            deck.turn(-STEP);
        }
        let mut held = Vec::new();
        let mut out = Vec::new();
        // Держим до истечения HOLD (0,28 с): к 0,26 с пластинка почти замерла без отката назад.
        for _ in 0..52 {
            if !deck.play(&mut out) {
                deck.push(&tone(at, 1152));
                at += 1152;
                assert!(deck.play(&mut out));
            }
            held.extend_from_slice(&out);
        }
        assert!(deck.place() >= place_before, "при торможении назад не откатывается");
        let still = &held[held.len() - 1200..];
        assert!(still.iter().all(|f| f.0.abs() < 0.01), "остановленная пластинка — тишина");
        assert!(deck.touched());
        while deck.touched() {
            run(&mut deck, &mut at, 0.005, tone, |_| 0.0);
        }
        // Пока пластинка тормозила, поток ждал. Дальше снова отсчёт в отсчёт с того же места.
        let place = at - (deck.behind() * RATE).round() as usize;
        let heard = run(&mut deck, &mut at, 2.0, tone, |_| 0.0);
        assert_eq!(heard, tone(place, heard.len()));
    }

    #[test]
    fn scratching_does_not_click() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 3.0, tone, |_| 0.0);
        let mut prev_head = deck.head;
        let mut next = 0.0;
        // Чередование мягких замедлений и ускорений.
        let (mut heard, mut out) = (Vec::new(), Vec::new());
        while (heard.len() as f64) < 2.0 * RATE {
            let t = heard.len() as f64 / RATE;
            if t >= next {
                next += 0.03;
                deck.turn(if (t / 0.12) as u32 % 2 == 0 { -STEP } else { STEP });
            }
            if deck.play(&mut out) {
                assert!(deck.speed() >= 0.0);
                assert!(deck.head >= prev_head);
                prev_head = deck.head;
                heard.extend_from_slice(&out);
            } else {
                deck.push(&tone(at, 1152));
                at += 1152;
            }
        }
        let jump = heard.windows(2).map(|w| (w[1].0 - w[0].0).abs()).fold(0.0, f32::max);
        assert!(jump < 0.16, "{jump}");
        assert!(heard.iter().all(|f| f.0.is_finite() && f.0.abs() <= 0.7));
    }

    #[test]
    fn the_start_of_the_past_is_a_wall() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 0.5, ramp, |_| 0.0);
        let heard = run(&mut deck, &mut at, 1.0, ramp, |_| -STEP);
        assert!(deck.head >= 0.0 && deck.speed() >= 0.0 && heard.iter().all(|f| f.0.is_finite()));
        run(&mut deck, &mut at, 2.0, ramp, |_| 0.0);
        assert!(!deck.touched(), "пластинка плавно возвращается к 1.0x");
    }

    #[test]
    fn only_ring_clicks_count() {
        assert_eq!(clicks(1, 104, 1), 1);
        assert_eq!(clicks(1, 109, 1), -1);
        assert_eq!(clicks(1, 115, 1), 1);
        assert_eq!(clicks(1, 114, 1), -1);
        assert_eq!(clicks(2, 8, 2), 1);
        assert_eq!(clicks(2, 7, -3), -1);
        assert_eq!(clicks(2, 8, 0), 0);
        assert_eq!(clicks(1, 104, 0), 0);
        assert_eq!(clicks(0, 104, 1), 0);
    }

    #[test]
    fn rapid_jog_accumulates_speed_smoothly_and_reverses_direction_cleanly() {
        let mut deck = Deck::new(true);
        let mut at = 0;
        run(&mut deck, &mut at, 0.5, tone, |_| 0.0);
        for _ in 0..80 {
            deck.push(&tone(at, 1152));
            at += 1152;
        }
        deck.set_active(true);
        deck.turn(STEP);
        assert!((deck.goal_speed - 1.025).abs() < 1e-9, "{}", deck.goal_speed);
        deck.turn(STEP);
        assert!((deck.goal_speed - 1.050).abs() < 1e-9, "{}", deck.goal_speed);
        deck.turn(STEP);
        assert!((deck.goal_speed - 1.075).abs() < 1e-9, "{}", deck.goal_speed);
        deck.turn(-STEP);
        deck.turn(-STEP);
        assert!((deck.goal_speed - 1.025).abs() < 1e-9, "{}", deck.goal_speed);
        for _ in 0..50 {
            deck.turn(-STEP);
        }
        assert_eq!(deck.goal_speed, 0.0);
        for _ in 0..100 {
            deck.turn(STEP);
        }
        assert_eq!(deck.goal_speed, MAX_SPEED);
    }

    #[test]
    fn mode_ends_by_itself_and_a_new_one_replaces_the_old() {
        let now = Instant::now();
        let first = engage(0.075, IDLE, now);
        assert!(active() && !expired(first, now + Duration::from_secs(4)));
        turned(first, -2, now + Duration::from_secs(4));
        assert!((take_turn(0.45) + 0.15).abs() < 1e-9);
        assert_eq!(take_turn(0.45), 0.0);
        assert!(has_music() && (rotation().unwrap() - 0.25).abs() < 1e-9);
        assert!(!expired(first, now + Duration::from_secs(8)));
        assert!(expired(first, now + Duration::from_secs(9)));
        talking(now + Duration::from_secs(20));
        assert!(!expired(first, now + Duration::from_secs(24)), "разговор кончился четыре секунды назад");
        assert!(expired(first, now + Duration::from_secs(25)));
        let second = engage(9.0, Duration::ZERO, now);
        assert!(expired(first, now) && !expired(second, now + Duration::from_secs(2)));
        turned(first, 1, now);
        assert_eq!(take_turn(0.0), 0.0, "прежний режим больше не крутит");
        assert!(stop() && !stop() && !active() && rotation().is_none());
        assert_eq!(take_turn(0.0), 0.0);
        talking(now);
        assert!(!active(), "разговор сам режим не включает");
    }
}
