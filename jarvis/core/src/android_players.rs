//! Плеер Алисы на Андроиде: играет ли он сейчас, и как сделать его тише, не трогая громкость колонки.
//!
//! Звуковая служба Андроида сама приглушает чужие плееры через `IPlayer.setVolume`. Делаем то же самое:
//! спрашиваем у неё список плееров и убавляем те, что принадлежат Алисе. Говорим со службой напрямую через
//! `/dev/binder`: запуск `dumpsys` или `cmd` стоил бы процесса на каждый вопрос.

use std::time::{Duration, Instant};

/// Плеер из списка звуковой службы.
#[derive(Clone, Debug, PartialEq)]
struct Player {
    id: i32,
    uid: i32,
    playing: bool,
    /// Место `IPlayer` в ответе, его достаёт из ответа `Binder`.
    handle: Option<u32>,
}

const STATE_STARTED: i32 = 2;
const NO_BUNDLE: i32 = -1977;
const FLAT_TAGS: i32 = 1;
const OBJECT: usize = 24;
const TYPE_HANDLE: u32 = 0x7368_2a85;

/// Ответ `getActivePlaybackConfigurations` (Android 9). `None` — формат не тот, лучше не трогать ничего.
fn parse_players(reply: &[u8]) -> Option<Vec<Player>> {
    let mut r = Reader(reply);
    if r.int()? != 0 {
        return None; // исключение вместо ответа
    }
    let count = r.int()?;
    if !(0..=64).contains(&count) {
        return None;
    }
    let mut players = Vec::new();
    for _ in 0..count {
        if r.int()? == 0 {
            continue;
        }
        let (id, _kind, uid, _pid, state) = (r.int()?, r.int()?, r.int()?, r.int()?, r.int()?);
        // AudioAttributes: назначение, содержимое, источник, флаги, вид меток, метки, связка.
        let (_usage, _content, _source, _flags) = (r.int()?, r.int()?, r.int()?, r.int()?);
        if r.int()? & FLAT_TAGS != 0 {
            r.string()?;
        } else {
            for _ in 0..r.int()?.max(0) {
                r.string()?;
            }
        }
        if r.int()? != NO_BUNDLE {
            return None;
        }
        let object = r.take(OBJECT)?;
        let word = |at: usize| u32::from_le_bytes(object[at..at + 4].try_into().unwrap());
        let handle = (word(0) == TYPE_HANDLE).then(|| word(8));
        players.push(Player { id, uid, playing: state == STATE_STARTED, handle });
    }
    Some(players)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    fn int(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    /// Строка в UTF-16 с нулём на конце, длина -1 — пустая ссылка.
    fn string(&mut self) -> Option<()> {
        let len = self.int()?;
        if len >= 0 {
            self.take(((len as usize).checked_add(1)?.checked_mul(2)?).next_multiple_of(4))?;
        }
        Some(())
    }
}

/// Тело вызова: заголовок с именем интерфейса и числа за ним.
fn request(interface: &str) -> Vec<u8> {
    const STRICT_MODE: i32 = 0x100;
    let mut out = STRICT_MODE.to_le_bytes().to_vec();
    put_string(&mut out, interface);
    out
}

fn put_string(out: &mut Vec<u8>, text: &str) {
    out.extend((text.encode_utf16().count() as i32).to_le_bytes());
    text.encode_utf16().chain([0]).for_each(|c| out.extend(c.to_le_bytes()));
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Возвращаем громкость не рывком.
const RISE: Duration = Duration::from_millis(700);

/// Множитель громкости для глубины приглушения в децибелах (`6..=30` дБ).
fn quiet_gain(db: f64) -> f32 {
    let clamped = if db.is_finite() {
        db.clamp(6.0, 30.0)
    } else {
        crate::speakervol::DEFAULT_DUCK_DB
    };
    10f32.powf(-(clamped as f32) / 20.0)
}

/// Громкость плеера сейчас: сразу тихо, обратно плавно.
fn volume(quiet: bool, released: Option<Instant>, now: Instant, floor: f32) -> f32 {
    let floor = floor.clamp(0.01, 1.0);
    if quiet {
        return floor;
    }
    let Some(at) = released else { return 1.0 };
    let x = (now.saturating_duration_since(at).as_secs_f32() / RISE.as_secs_f32()).clamp(0.0, 1.0);
    // Ровный подъём на слух — ровный в децибелах.
    floor.powf(1.0 - x)
}

#[cfg(target_os = "linux")]
pub use live::{bt_playing, playing, start, talking};

#[cfg(not(target_os = "linux"))]
pub use nowhere::{bt_playing, playing, start, talking};

/// Не колонка: плеера Алисы нет.
#[cfg(not(target_os = "linux"))]
mod nowhere {
    pub fn start(_uid: u32) {}
    pub fn talking(_now: bool) {}
    pub fn playing() -> bool { false }
    pub fn bt_playing() -> bool { false }
}

/// Кого приглушать во время разговора: Алису (`com.yandex.io.sdk`), приём Bluetooth (`1002`)
/// и пользовательские Android-приложения (например, `com.yandex.tv.music`, `uid >= 10000`).
/// Никогда не трогаем root (`0`) и `system` (`1000`).
fn should_track_uid(player_uid: i32, alice_uid: u32) -> bool {
    player_uid == alice_uid as i32 || player_uid == 1002 || player_uid >= 10_000
}

/// Приложение Алисы на Станции Макс.
pub fn alice_uid() -> Option<u32> {
    if crate::hardware::station_model().id != "max" { return None; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/data/data/com.yandex.io.sdk").ok().map(|m| m.uid())
    }
    #[cfg(not(unix))]
    None
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use std::{
        io,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        sync::{
            Condvar, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    static PLAYING: AtomicBool = AtomicBool::new(false);
    static BT_PLAYING: AtomicBool = AtomicBool::new(false);
    static TALKING: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

    /// Играет ли сейчас что-нибудь у Алисы, Bluetooth или медиаприложений Android.
    pub fn playing() -> bool {
        PLAYING.load(Ordering::Relaxed)
    }

    /// Идёт ли сейчас воспроизведение через Android Bluetooth A2DP Sink (`uid = 1002`).
    pub fn bt_playing() -> bool {
        BT_PLAYING.load(Ordering::Relaxed)
    }

    /// Идёт разговор с Джарвисом: музыка Алисы на это время тише.
    pub fn talking(now: bool) {
        let mut talk = TALKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if *talk != now {
            *talk = now;
            TALKING.1.notify_all();
        }
    }

    /// Следит за плеером Алисы. `uid` — её приложение.
    pub fn start(uid: u32) {
        std::thread::Builder::new()
            .name("alice-player".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut failures = 0;
                while failures < 5 {
                    match Binder::open().and_then(|binder| watch(binder, uid)) {
                        Ok(()) => return,
                        Err(e) => {
                            failures += 1;
                            PLAYING.store(false, Ordering::Relaxed);
                            BT_PLAYING.store(false, Ordering::Relaxed);
                            log::warn!("плеер Алисы: {e}");
                            std::thread::sleep(Duration::from_secs(20));
                        }
                    }
                }
            })
            .ok();
    }

    fn watch(mut binder: Binder, uid: u32) -> io::Result<()> {
        const USUAL: Duration = Duration::from_millis(1000);
        let audio = binder.service("audio")?;
        let (mut quiet, mut released, mut floor) = (
            false,
            None,
            quiet_gain(crate::speakervol::DEFAULT_DUCK_DB),
        );
        loop {
            let now = Instant::now();
            // Музыка началась посреди разговора или сменился трек: у нового плеера громкость полная.
            let players: Vec<_> = binder
                .players(audio)?
                .into_iter()
                .filter(|p| should_track_uid(p.uid, uid) && p.playing)
                .collect();
            PLAYING.store(!players.is_empty(), Ordering::Relaxed);
            BT_PLAYING.store(players.iter().any(|p| p.uid == 1002), Ordering::Relaxed);
            if quiet || released.is_some() {
                let level = volume(quiet, released, now, floor);
                for handle in players.iter().filter_map(|p| p.handle) {
                    binder.set_volume(handle, level)?;
                }
                if level >= 1.0 {
                    released = None;
                }
            }
            binder.forget()?;
            let wait = if released.is_some() { Duration::from_millis(30) } else if quiet { Duration::from_millis(300) } else { USUAL };
            let talk = TALKING.0.lock().unwrap_or_else(|e| e.into_inner());
            let (talk, _) = TALKING.1.wait_timeout_while(talk, wait, |talk| *talk == quiet).unwrap_or_else(|e| e.into_inner());
            if *talk != quiet {
                quiet = *talk;
                if quiet {
                    floor = quiet_gain(crate::speakervol::duck_db());
                }
                released = (!quiet).then(Instant::now);
            }
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct Transaction {
        target: u64,
        cookie: u64,
        code: u32,
        flags: u32,
        pid: i32,
        uid: u32,
        size: u64,
        offsets_size: u64,
        data: u64,
        offsets: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct WriteRead {
        write_size: i64,
        written: i64,
        write: u64,
        read_size: i64,
        read: i64,
        into: u64,
    }

    const TRANSACTION: usize = std::mem::size_of::<Transaction>();
    const WRITE_READ: u32 = 0xc030_6201;
    const BC_TRANSACTION: u32 = 0x4040_6300;
    const BC_FREE_BUFFER: u32 = 0x4008_6303;
    const BC_ACQUIRE: u32 = 0x4004_6305;
    const BC_RELEASE: u32 = 0x4004_6306;
    const BR_REPLY: u32 = 0x8040_7203;
    const BR_COMPLETE: u32 = 0x7206;
    const BR_DEAD: u32 = 0x7205;
    const BR_FAILED: u32 = 0x7211;
    const ONE_WAY: u32 = 1;
    const MAP: usize = 128 * 1024;

    struct Binder {
        fd: OwnedFd,
        map: *mut libc::c_void,
        /// Плееры, на которые держим ссылки, пока меняем громкость.
        held: Vec<u32>,
    }

    // Окно памяти принадлежит одному `Binder`, а он живёт в одном потоке.
    unsafe impl Send for Binder {}

    impl Drop for Binder {
        fn drop(&mut self) {
            unsafe { libc::munmap(self.map, MAP) };
        }
    }

    fn bad(what: &str) -> io::Error {
        io::Error::other(what.to_owned())
    }

    impl Binder {
        fn open() -> io::Result<Self> {
            let fd = unsafe { libc::open(c"/dev/binder".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let map = unsafe { libc::mmap(std::ptr::null_mut(), MAP, libc::PROT_READ, libc::MAP_PRIVATE | libc::MAP_NORESERVE, fd.as_raw_fd(), 0) };
            if map == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { fd, map, held: Vec::new() })
        }

        fn exchange(&self, write: &[u8], read: &mut [u8]) -> io::Result<usize> {
            let mut io = WriteRead {
                write_size: write.len() as i64,
                write: write.as_ptr() as u64,
                read_size: read.len() as i64,
                into: read.as_mut_ptr() as u64,
                ..Default::default()
            };
            loop {
                if unsafe { libc::ioctl(self.fd.as_raw_fd(), WRITE_READ as _, &mut io) } >= 0 {
                    return Ok(io.read as usize);
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }

        fn order(&self, command: u32, argument: &[u8]) -> io::Result<()> {
            let mut write = command.to_ne_bytes().to_vec();
            write.extend_from_slice(argument);
            self.exchange(&write, &mut []).map(drop)
        }

        /// Вызов службы. Из ответа можно взять ссылки, пока `keep` не вернулся.
        fn call<T>(&self, handle: u32, code: u32, flags: u32, data: &[u8], keep: impl FnOnce(&[u8]) -> io::Result<T>) -> io::Result<T> {
            let transaction = Transaction {
                target: handle.into(),
                code,
                flags,
                size: data.len() as u64,
                data: data.as_ptr() as u64,
                ..Default::default()
            };
            let mut write = BC_TRANSACTION.to_ne_bytes().to_vec();
            write.extend_from_slice(unsafe { std::slice::from_raw_parts((&raw const transaction).cast(), TRANSACTION) });
            let mut keep = Some(keep);
            loop {
                let mut read = [0u8; 512];
                let n = self.exchange(&write, &mut read)?;
                write.clear();
                let mut at = 0;
                while at + 4 <= n {
                    let command = u32::from_ne_bytes(read[at..at + 4].try_into().unwrap());
                    at += 4;
                    match command {
                        BR_REPLY => {
                            if at + TRANSACTION > n {
                                return Err(bad("обрезанный ответ"));
                            }
                            let reply: Transaction = unsafe { std::ptr::read_unaligned(read[at..].as_ptr().cast()) };
                            const STATUS: u32 = 8;
                            let result = if reply.flags & STATUS != 0 {
                                Err(bad("служба отказала"))
                            } else {
                                let body = if reply.size == 0 { &[][..] } else {
                                    unsafe { std::slice::from_raw_parts(reply.data as *const u8, reply.size as usize) }
                                };
                                keep.take().map_or_else(|| Err(bad("лишний ответ")), |keep| keep(body))
                            };
                            self.order(BC_FREE_BUFFER, &reply.data.to_ne_bytes())?;
                            return result;
                        }
                        BR_COMPLETE if flags & ONE_WAY != 0 => {
                            return keep.take().map_or_else(|| Err(bad("лишний ответ")), |keep| keep(&[]));
                        }
                        BR_DEAD => return Err(bad("служба завершилась")),
                        BR_FAILED => return Err(bad("вызов не прошёл")),
                        // Размер довеска записан в самой команде.
                        other => at += (other >> 16 & 0x3fff) as usize,
                    }
                }
            }
        }

        fn service(&self, name: &str) -> io::Result<u32> {
            let mut data = request("android.os.IServiceManager");
            put_string(&mut data, name);
            self.call(0, 2, 0, &data, |reply| {
                let object = reply.get(..OBJECT).ok_or_else(|| bad("нет звуковой службы"))?;
                let word = |at: usize| u32::from_le_bytes(object[at..at + 4].try_into().unwrap());
                if word(0) != TYPE_HANDLE {
                    return Err(bad("нет звуковой службы"));
                }
                self.order(BC_ACQUIRE, &word(8).to_ne_bytes())?;
                Ok(word(8))
            })
        }

        fn players(&mut self, audio: u32) -> io::Result<Vec<Player>> {
            const ACTIVE_PLAYERS: u32 = 76;
            let players = self.call(audio, ACTIVE_PLAYERS, 0, &request("android.media.IAudioService"), |reply| {
                let players = parse_players(reply).ok_or_else(|| bad("незнакомый список плееров"))?;
                for handle in players.iter().filter_map(|p| p.handle) {
                    self.order(BC_ACQUIRE, &handle.to_ne_bytes())?;
                }
                Ok(players)
            })?;
            self.held.extend(players.iter().filter_map(|p| p.handle));
            Ok(players)
        }

        fn set_volume(&self, player: u32, level: f32) -> io::Result<()> {
            const SET_VOLUME: u32 = 4;
            let mut data = request("android.media.IPlayer");
            data.extend(level.to_le_bytes());
            match self.call(player, SET_VOLUME, ONE_WAY, &data, |_| Ok(())) {
                // Трек кончился между вопросом и ответом: убавлять уже нечего.
                Err(e) if e.raw_os_error().is_none() => Ok(()),
                other => other,
            }
        }

        fn forget(&mut self) -> io::Result<()> {
            for handle in std::mem::take(&mut self.held) {
                self.order(BC_RELEASE, &handle.to_ne_bytes())?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(out: &mut Vec<u8>, id: i32, uid: i32, state: i32, handle: u32) {
        for v in [1, id, 11, uid, 4405, state, 4, 0, 0, 0, FLAT_TAGS] { out.extend(v.to_le_bytes()); }
        put_string(out, "");
        out.extend(NO_BUNDLE.to_le_bytes());
        for v in [TYPE_HANDLE, 0x100, handle, 0, 0, 0] { out.extend(v.to_le_bytes()); }
    }

    #[test]
    fn reads_the_list_of_players() {
        let mut reply = [0i32.to_le_bytes(), 2i32.to_le_bytes()].concat();
        player(&mut reply, 87, 10038, STATE_STARTED, 7);
        player(&mut reply, 88, 0, 3, 9);
        assert_eq!(parse_players(&reply).unwrap(), [
            Player { id: 87, uid: 10038, playing: true, handle: Some(7) },
            Player { id: 88, uid: 0, playing: false, handle: Some(9) },
        ]);
        assert_eq!(parse_players(&[0; 8]).unwrap(), []);
    }

    #[test]
    fn an_unknown_answer_changes_nothing() {
        assert_eq!(parse_players(&[]), None);
        assert_eq!(parse_players(&(-1i32).to_le_bytes()), None, "служба отказала");
        assert_eq!(parse_players(&[0i32.to_le_bytes(), 1000i32.to_le_bytes()].concat()), None);
        let mut reply = [0i32.to_le_bytes(), 1i32.to_le_bytes()].concat();
        player(&mut reply, 87, 10038, STATE_STARTED, 7);
        for cut in 8..reply.len() {
            assert_eq!(parse_players(&reply[..cut]), None, "обрезано на {cut}");
        }
    }

    #[test]
    fn strings_are_padded_like_android_does() {
        let mut out = Vec::new();
        put_string(&mut out, "audio");
        assert_eq!(out.len(), 4 + 12);
        assert_eq!(out[..6], [5, 0, 0, 0, b'a', 0]);
        put_string(&mut out, "abc");
        assert_eq!(out.len(), 16 + 4 + 8);
        assert_eq!(request("x")[..4], [0, 1, 0, 0]);
    }

    #[test]
    fn music_drops_at_once_and_comes_back_smoothly() {
        let t = Instant::now();
        let floor = quiet_gain(18.0);
        assert!((floor - 0.12589254).abs() < 1e-4);
        assert!((quiet_gain(14.0) - 0.19952624).abs() < 1e-4);
        assert!((quiet_gain(f64::NAN) - quiet_gain(crate::speakervol::DEFAULT_DUCK_DB)).abs() < 1e-6);
        assert!((quiet_gain(0.0) - quiet_gain(6.0)).abs() < 1e-6);
        assert!((quiet_gain(60.0) - quiet_gain(30.0)).abs() < 1e-6);
        assert_eq!(volume(true, None, t, floor), floor);
        assert_eq!(volume(false, None, t, floor), 1.0);
        let levels: Vec<f32> = (0..=70).map(|i| volume(false, Some(t), t + Duration::from_millis(10 * i), floor)).collect();
        assert!((levels[0] - floor).abs() < 1e-6 && levels[70] == 1.0);
        assert!(levels.windows(2).all(|w| w[1] > w[0] && w[1] / w[0] < 1.04), "без рывков");
    }

    #[test]
    fn tracks_alice_bluetooth_and_user_apps_without_ducking_root_or_system() {
        assert!(should_track_uid(10038, 10038));
        assert!(should_track_uid(1002, 10038));
        assert!(should_track_uid(10056, 10038));
        assert!(!should_track_uid(0, 10038));
        assert!(!should_track_uid(1000, 10038));
        assert!(!should_track_uid(1041, 10038));
    }
}
