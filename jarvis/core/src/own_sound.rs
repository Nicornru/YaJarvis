//! Свой ли это голос. Прошивка Станции Макс вычитает из микрофона то, что играет колонка, но иногда на
//! секунду сбивается, и тогда колонка слышит себя так же ясно, как человека. Рядом с микрофонами она отдаёт
//! точную копию своего звука, поэтому проверяем сами: по копии считаем, сколько её должно быть слышно
//! в каждой полосе частот, и смотрим, есть ли в микрофоне что-то сверх этого.
use std::{collections::VecDeque, f32::consts::TAU};

const RATE: f32 = 16_000.0;
const BANDS: usize = 13;
/// Середины полос, Гц.
const CENTER: [f32; BANDS] = [220.0, 370.0, 520.0, 700.0, 920.0, 1200.0, 1520.0, 1940.0, 2480.0, 3180.0, 4120.0, 5400.0, 6900.0];
/// Какую долю своего звука слышит сырой микрофон, дБ: замер 29.12.2026, дальше подстраивается сама.
const HEARD: [f32; BANDS] = [-26.0, -25.0, -28.0, -29.0, -27.0, -28.0, -30.0, -31.0, -33.0, -32.0, -33.0, -35.0, -35.0];
/// Очищенная дорожка громче сырой: по мощности, с усилением прослойки.
const CLEANED: f32 = 5.6;
/// И позже неё на 98,2 мс, это пять кадров по 20 мс.
const LATE: usize = 5;
/// Запас над ожидаемым эхом и как быстро оно стихает в комнате за кадр.
const MARGIN: f32 = 4.0;
const ROOM: f32 = 0.6;
/// Судим по последней четверти секунды.
const WINDOW: usize = 12;
/// Меньшая доля чужого звука — это сама колонка. У неё бывает до 0,25, у человека поверх ответа обычно 0,5.
const FOREIGN: f32 = 0.25;
/// Тихого человека громкое эхо «объясняет» одной силой, но рисунок звука у него свой. Насколько похожи
/// картины полос микрофона и ожидаемого эха: у самой колонки 0,75–0,9, у человека 0–0,7.
const ALIKE: f32 = 0.6;
/// Свой звук должен быть слышен не тише этого (мощность), а слышен в восемь раз слабее: прошивка вычитает.
const SURE: f32 = 6_400.0;
const CANCELLED: f32 = 8.0;
/// Столько кадров, 0,3 с, помним про громкий звук и про доказательство. Дольше нельзя: сбой прошивки может начаться
/// сразу за тишиной.
const PROOF: usize = 15;
/// Тише этого в полосе только шум.
const FLOOR: f32 = 30.0;
/// На столько за кадр подстраиваем слышимость, и с какой мощности своего звука в полосе ей можно верить.
const LEARN: f32 = 1.12;
const AUDIBLE: f32 = 2_500.0;

/// Полосовые фильтры и мощность в каждой полосе за кадр.
struct Bank([(f32, f32, f32, [f32; 4]); BANDS]);

impl Default for Bank {
    fn default() -> Self {
        Self(CENTER.map(|hz| {
            let w = TAU * hz / RATE;
            let alpha = w.sin() / (2.0 * 3.2);
            let a0 = 1.0 + alpha;
            (alpha / a0, -2.0 * w.cos() / a0, (1.0 - alpha) / a0, [0.0; 4])
        }))
    }
}

impl Bank {
    fn power(&mut self, pcm: &[i16]) -> [f32; BANDS] {
        std::array::from_fn(|i| {
            let (b, a1, a2, [mut x1, mut x2, mut y1, mut y2]) = self.0[i];
            let mut sum = 0.0;
            for &v in pcm {
                let x = f32::from(v);
                let y = b * (x - x2) - a1 * y1 - a2 * y2;
                (x2, x1, y2, y1) = (x1, x, y1, y);
                sum += y * y;
            }
            self.0[i].3 = [x1, x2, y1, y2];
            sum / pcm.len().max(1) as f32
        })
    }
}

/// Что было в очищенной дорожке за кадр.
struct Moment {
    /// Прошивка справилась: в дорожке почти тишина, рисунок звука по ней не судят.
    cancelled: bool,
    /// Мощность сверх ожидаемого эха и вся.
    foreign: f32,
    all: f32,
    /// Громкость полос в микрофоне и в ожидаемом эхе.
    heard: [f32; BANDS],
    expected: [f32; BANDS],
}

pub struct OwnSound {
    lanes: [Bank; 3],
    heard: [f32; BANDS],
    /// Ожидаемое эхо по кадрам, последнее — нынешнее: с затуханием в комнате и без него.
    echo: VecDeque<[f32; BANDS]>,
    direct: VecDeque<[f32; BANDS]>,
    /// Сколько кадров назад микрофон был громким и сколько назад после этого затих под свой звук.
    since_loud: usize,
    since_proof: usize,
    recent: VecDeque<Moment>,
}

impl Default for OwnSound {
    fn default() -> Self {
        Self {
            lanes: Default::default(),
            heard: HEARD.map(|db| 10f32.powf(db / 10.0)),
            echo: VecDeque::from(vec![[0.0; BANDS]; LATE + 2]),
            direct: VecDeque::from(vec![[0.0; BANDS]; LATE + 2]),
            since_loud: PROOF,
            since_proof: PROOF,
            recent: VecDeque::new(),
        }
    }
}

impl OwnSound {
    /// Очередные 20 мс очищенного и сырого микрофона и своего звука. `cancelled` — прошивка сейчас
    /// справляется: в сыром только эхо, и по нему можно уточнить, как комната слышит колонку.
    pub fn hear(&mut self, clean: &[i16], raw: &[i16], own: &[i16], cancelled: bool) {
        let [clean, raw, own] = [(0, clean), (1, raw), (2, own)].map(|(i, pcm)| self.lanes[i].power(pcm));
        let before = self.echo[self.echo.len() - 1];
        let echo: [f32; BANDS] = std::array::from_fn(|i| (own[i] * self.heard[i]).max(before[i] * ROOM));
        if cancelled {
            for (i, heard) in self.heard.iter_mut().enumerate() {
                if own[i] > AUDIBLE && own[i] * *heard >= before[i] {
                    *heard = (*heard * if raw[i] > echo[i] { LEARN } else { 1.0 / LEARN }).clamp(1e-5, 1.0);
                }
            }
        }
        self.direct.pop_front();
        self.direct.push_back(std::array::from_fn(|i| own[i] * self.heard[i]));
        self.echo.pop_front();
        self.echo.push_back(echo);
        // Дорожки сходятся с точностью до кадра: берём большее из соседних.
        let expected: [f32; BANDS] = std::array::from_fn(|i| {
            self.echo.iter().take(3).map(|echo| echo[i]).fold(0.0, f32::max) * CLEANED
        });
        // Между громкими кусками тихо, хотя колонка играет: прошивка вычитает, и громкое сказал человек.
        let surely = (0..BANDS)
            .map(|i| self.direct.iter().take(3).map(|echo| echo[i]).fold(f32::INFINITY, f32::min) * CLEANED)
            .sum::<f32>();
        let proof = surely > SURE && clean.iter().sum::<f32>() * CANCELLED < surely && self.since_loud < PROOF;
        self.since_proof = if proof { 0 } else { (self.since_proof + 1).min(PROOF) };
        self.since_loud = if cancelled { (self.since_loud + 1).min(PROOF) } else { 0 };
        if self.recent.len() == WINDOW { self.recent.pop_front(); }
        self.recent.push_back(Moment {
            cancelled,
            foreign: clean.iter().zip(expected).map(|(clean, echo)| (clean - echo * MARGIN).max(0.0)).sum(),
            all: clean.iter().sum(),
            heard: clean.map(|power| (power + FLOOR).ln()),
            expected: expected.map(|power| (power + FLOOR).ln()),
        });
    }

    /// Какую долю звука в очищенной дорожке сама колонка не объясняет.
    pub fn foreign(&self) -> f32 {
        let (foreign, all) = self.recent.iter().fold((0.0, 0.0), |sum, at| (sum.0 + at.foreign, sum.1 + at.all));
        foreign / f32::max(all, 1.0)
    }

    /// Насколько картина звука в микрофоне повторяет ожидаемое эхо: 1 — в точности.
    pub fn alike(&self) -> f32 {
        let pairs = || self.recent.iter().filter(|at| !at.cancelled).flat_map(|at| at.heard.iter().zip(&at.expected));
        let count = pairs().count().max(1) as f32;
        let (a, b) = pairs().fold((0.0, 0.0), |sum, (a, b)| (sum.0 + a, sum.1 + b));
        let (a, b) = (a / count, b / count);
        let (mut both, mut heard, mut expected) = (0.0, 0.0, 1e-6);
        for (x, y) in pairs() {
            let (x, y) = (x - a, y - b);
            (both, heard, expected) = (both + x * y, heard + x * x, expected + y * y);
        }
        both / (heard * expected).sqrt().max(1e-6)
    }

    pub fn ours(&self) -> bool {
        self.foreign() < FOREIGN && self.alike() >= ALIKE && self.since_proof >= PROOF
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const FRAME: usize = 320;

    /// Слоги с гласными: высота голоса, две форманты, сколько слогов в секунду.
    #[derive(Clone, Copy)]
    pub struct Voice(pub f32, pub [f32; 2], pub f32);
    pub const STATION: Voice = Voice(120.0, [600.0, 1200.0], 4.0);
    pub const PERSON: Voice = Voice(210.0, [420.0, 2300.0], 3.1);

    pub fn voice(i: usize, Voice(pitch, [low, high], pace): Voice, volume: f32) -> f32 {
        let t = i as f32 / RATE;
        let vowel = (1..=20).map(|k| {
            let hz = pitch * k as f32;
            let near = |at: f32, wide: f32| (-((hz - at) / wide).powi(2)).exp();
            (t * hz * TAU).sin() * (near(low, 250.0) + 0.7 * near(high + 300.0 * (t * 9.0).sin(), 400.0))
        }).sum::<f32>();
        vowel * (0.5 + 0.5 * (t * pace * TAU).sin()) * volume
    }

    /// Доля кадров, где звук признан своим. `own` и `person` — громкость, `leak` — как комната слышит
    /// колонку, `cancelled` — прошивка вычитает свой звук.
    fn ours(sound: &mut OwnSound, frames: std::ops::Range<usize>, own: f32, person: f32, leak: f32, cancelled: bool) -> f32 {
        let played = |i: usize| voice(i, STATION, own);
        let said = |i: usize| voice(i, PERSON, person);
        let raw = |i: usize| played(i) * leak + said(i);
        let count = frames.len() as f32;
        frames.filter(|frame| {
            let lane = |f: &dyn Fn(usize) -> f32| (frame * FRAME..(frame + 1) * FRAME).map(|i| f(i) as i16).collect::<Vec<_>>();
            let clean = lane(&|i| i.checked_sub(1571).map_or(0.0, |i| if cancelled { said(i) } else { raw(i) } * 2.37));
            sound.hear(&clean, &lane(&raw), &lane(&played), cancelled && person == 0.0);
            sound.ours()
        }).count() as f32 / count
    }

    #[test]
    fn our_own_voice_is_recognised_when_the_firmware_fails_to_cancel_it() {
        assert!(ours(&mut OwnSound::default(), 0..200, 6000.0, 0.0, 0.05, false) > 0.95);
    }

    #[test]
    fn a_person_is_heard_over_our_voice_and_in_silence() {
        let mut sound = OwnSound::default();
        ours(&mut sound, 0..150, 6000.0, 0.0, 0.05, true);
        assert!(ours(&mut sound, 150..250, 6000.0, 260.0, 0.05, true) < 0.25);
        // Колонка молчит: своего звука нет, объяснять им нечего.
        assert!(ours(&mut OwnSound::default(), 10..110, 0.0, 260.0, 0.05, true) < 0.05);
    }

    #[test]
    fn the_first_moment_of_a_failure_is_already_ours() {
        let mut sound = OwnSound::default();
        ours(&mut sound, 0..150, 6000.0, 0.0, 0.05, true);
        assert_eq!(ours(&mut sound, 150..158, 6000.0, 0.0, 0.05, false), 1.0);
    }

    #[test]
    fn a_louder_room_is_learned() {
        let mut sound = OwnSound::default();
        let before = ours(&mut OwnSound::default(), 0..200, 6000.0, 0.0, 0.2, false);
        assert!(before < 0.5, "без подстройки громкое эхо похоже на человека: {before}");
        ours(&mut sound, 0..150, 6000.0, 0.0, 0.2, true);
        assert!(ours(&mut sound, 150..350, 6000.0, 0.0, 0.2, false) > 0.95);
    }
}
