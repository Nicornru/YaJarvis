//! HTTP-маршруты для звука с компьютера (`POST /api/sound/computer`, статус, скачивание, сброс ключа).

use super::{App, bad, ok, reply};
use crate::pc_sound::{
    self, ActiveSink, AppConfig, BLOCK_BYTES, Frame, FrameDecoder, GainRamp, JitterQueue, KickReason,
    PriorityArbitrator, target_gain,
};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, watch};

pub async fn status(State(app): State<App>) -> Response {
    let st = app.pc_sound.status();
    let (key_set, key_tail, https_only) = app.store.with(|s| {
        (
            !s.pc_sound_key.is_empty(),
            super::state::mask(&s.pc_sound_key),
            s.https_only,
        )
    });
    reply(
        StatusCode::OK,
        json!({
            "available": pc_sound::app_available(&app.data_dir),
            "connected": st.connected,
            "playing": st.playing,
            "computer": st.computer,
            "reserve_ms": st.reserve_ms,
            "key_set": key_set,
            "key_tail": key_tail,
            "https_only": https_only,
            "port": app.mdns.panel_port(),
            "local_domain": app.mdns.active_domain(),
        }),
    )
}

pub async fn download_app(
    State(app): State<App>,
    headers: HeaderMap,
    https_ext: Option<axum::Extension<super::tls::IsHttps>>,
) -> Response {
    let Some(template) = pc_sound::app_template(&app.data_dir) else {
        return reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Программа для Windows не встроена в эту сборку"}),
        );
    };
    let key = match ensure_key(&app) {
        Ok(k) => k,
        Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": e})),
    };
    let is_https = https_ext.is_some_and(|e| e.0.0);
    let host_hdr = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let mdns_domain = app.mdns.active_domain();
    let panel_port = app.mdns.panel_port();
    let lan_ip = tokio::task::spawn_blocking(crate::wifi::has_ipv4_on_wlan0).await.ok().flatten();
    let (host, local, port) = pc_sound::resolve_app_target(
        host_hdr,
        is_https,
        &mdns_domain,
        panel_port,
        lan_ip.as_deref(),
    );
    let room = app.store.with(|s| s.speaker_room.trim().to_string());
    let name = if !room.is_empty() {
        room
    } else {
        crate::hardware::station_model().name.to_string()
    };
    let cfg = AppConfig { host, local, port, key, name };
    let stamped = match pc_sound::stamp_exe(&template, &cfg) {
        Ok(bytes) => bytes,
        Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": e})),
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"YaJarvis-Sound.exe\"; filename*=UTF-8''YaJarvis%20%D0%97%D0%B2%D1%83%D0%BA.exe",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        stamped,
    )
        .into_response()
}

fn ensure_key(app: &App) -> Result<String, String> {
    let existing = app.store.with(|s| s.pc_sound_key.clone());
    if !existing.is_empty() {
        return Ok(existing);
    }
    let key = crate::settings::rand_hex(32);
    app.store
        .update(|s| -> std::io::Result<()> {
            if s.pc_sound_key.is_empty() {
                s.pc_sound_key = key.clone();
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    Ok(app.store.with(|s| s.pc_sound_key.clone()))
}

pub async fn reset_key(State(app): State<App>) -> Response {
    if let Err(e) = app.store.update(|s| -> std::io::Result<()> {
        s.pc_sound_key.clear();
        Ok(())
    }) {
        return bad(e.to_string());
    }
    app.pc_sound.kick_key_reset();
    log::info!("звук с компьютера: ключ сброшен");
    ok()
}

fn sanitize_computer(headers: &HeaderMap) -> String {
    headers
        .get("x-computer")
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .trim()
                .chars()
                .take(64)
                .collect::<String>()
        })
        .unwrap_or_default()
}

async fn writer_task(
    app: App,
    session_id: u64,
    queue: Arc<Mutex<JitterQueue>>,
    wake: Arc<Notify>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut sink: Option<ActiveSink> = None;
    let mut ramp = GainRamp::new();
    let mut eq = crate::mp3_stream::Eq::new();
    let mut arb = PriorityArbitrator::new();
    let mut block = Vec::with_capacity(BLOCK_BYTES);
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_status: Option<(bool, u32)> = None;
    let mut update_hub = |playing: bool, reserve_ms: u32| {
        if last_status != Some((playing, reserve_ms)) {
            app.pc_sound.update_status(session_id, playing, reserve_ms);
            last_status = Some((playing, reserve_ms));
        }
    };

    loop {
        if *stop_rx.borrow() {
            break;
        }
        let has_data = queue.lock().unwrap().has_pending();
        if sink.is_none() && !has_data {
            let reserve = queue.lock().unwrap().reserve_ms();
            update_hub(false, reserve);
            tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                _ = wake.notified() => continue,
            }
        }

        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            _ = tick.tick() => {}
        }

        let (pull, reserve_ms) = {
            let mut q = queue.lock().unwrap();
            (q.pull_block(&mut block), q.reserve_ms())
        };

        let speaker_music = app.engine.music.playing();
        let prio = arb.step(Instant::now(), pull.audible, speaker_music);
        if prio.pause_speaker_music {
            let music = app.engine.music.clone();
            let plugins = app.plugins.clone();
            tokio::spawn(async move {
                music.pause_all(&plugins).await;
            });
        }

        let hard_muted = crate::multiroom::house::in_call()
            || app.timers.is_ringing()
            || app.engine.is_alarm_streaming()
            || app.engine.is_alarm_previewing()
            || prio.mute_pc;
        let ducked = !hard_muted && app.engine.duck_plugin_music();
        let target = target_gain(hard_muted, ducked);

        if pull.close_sink {
            if let Some(s) = sink.take() {
                s.close();
            }
            ramp = GainRamp::new();
            update_hub(false, reserve_ms);
            continue;
        }

        if pull.audible {
            eq.process_s16le(&mut block);
        }
        ramp.apply(&mut block, target);

        if hard_muted && ramp.is_zero() {
            if let Some(s) = sink.take() {
                s.close();
            }
            update_hub(false, reserve_ms);
            continue;
        }

        let cur_bt = crate::bluetooth::output_pcm_for(crate::bluetooth::AudioRole::Music);
        if let Some(ref s) = sink
            && !s.matches_bt(&cur_bt)
            && let Some(old) = sink.take()
        {
            old.close();
        }

        if sink.is_none() {
            if hard_muted {
                update_hub(false, reserve_ms);
                continue;
            }
            let _lock = tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                g = app.pc_sound.playback_lock.lock() => g,
            };
            match app.pc_sound.open_sink(&app.data_dir) {
                Ok(opened) => {
                    sink = Some(opened);
                    eq = crate::mp3_stream::Eq::new();
                }
                Err(e) => {
                    log::warn!("звук с компьютера: не удалось открыть вывод: {e}");
                    update_hub(false, reserve_ms);
                    tokio::select! {
                        biased;
                        _ = stop_rx.changed() => break,
                        _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                    }
                    continue;
                }
            }
        }

        if let Some(s) = sink.as_mut() {
            let write_res = tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                r = s.write_block(&block) => r,
            };
            if let Err(e) = write_res {
                log::warn!("звук с компьютера: ошибка вывода: {e}");
                if let Some(old) = sink.take() {
                    old.close();
                }
                update_hub(false, reserve_ms);
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
                continue;
            }
        }

        update_hub(!hard_muted && !ramp.is_zero(), reserve_ms);
    }

    if let Some(s) = sink.take() {
        s.close();
    }
    let reserve_ms = queue.lock().unwrap().reserve_ms();
    app.pc_sound.update_status(session_id, false, reserve_ms);
}

pub async fn stream(State(app): State<App>, headers: HeaderMap, body: Body) -> Response {
    let computer = sanitize_computer(&headers);
    let (guard, mut kick_rx) = app.pc_sound.begin(computer.clone());
    let session_id = guard.id;
    let queue = Arc::new(Mutex::new(JitterQueue::new()));
    let wake = Arc::new(Notify::new());
    let (stop_tx, stop_rx) = watch::channel(false);
    let writer = tokio::spawn(writer_task(app.clone(), session_id, queue.clone(), wake.clone(), stop_rx));
    let timeout = app.pc_sound.read_timeout();
    let mut deadline = tokio::time::Instant::now() + timeout;
    let mut decoder = FrameDecoder::new();
    let mut body_stream = body.into_data_stream();

    log::info!("звук с компьютера: подключён «{}»", if computer.is_empty() { "ПК" } else { &computer });

    let response = loop {
        let chunk = tokio::select! {
            biased;
            kick = &mut kick_rx => {
                break match kick {
                    Ok(KickReason::KeyReset) => reply(StatusCode::UNAUTHORIZED, json!({"error": "Ключ сброшен"})),
                    _ => reply(StatusCode::CONFLICT, json!({"error": "Подключился другой компьютер"})),
                };
            }
            res = tokio::time::timeout_at(deadline, body_stream.next()) => {
                match res {
                    Err(_) => break reply(StatusCode::REQUEST_TIMEOUT, json!({"error": "Нет данных от компьютера"})),
                    Ok(None) | Ok(Some(Err(_))) => break ok(),
                    Ok(Some(Ok(bytes))) => bytes,
                }
            }
        };
        decoder.push(&chunk);
        let mut bad_frame = None;
        loop {
            match decoder.next() {
                Ok(Some(Frame::Heartbeat)) => {
                    deadline = tokio::time::Instant::now() + timeout;
                }
                Ok(Some(Frame::Pcm(pcm))) => {
                    deadline = tokio::time::Instant::now() + timeout;
                    queue.lock().unwrap().push_pcm(&pcm);
                    wake.notify_one();
                }
                Ok(None) => break,
                Err(msg) => {
                    bad_frame = Some(msg);
                    break;
                }
            }
        }
        if let Some(msg) = bad_frame {
            break bad(msg);
        }
    };

    let _ = stop_tx.send(true);
    let _ = writer.await;
    drop(guard);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{Mic, Player, RawMicBuf},
        bio::BioStore,
        engine::Engine,
        journal::Journal,
        led::Leds,
        music::Music,
        pc_sound::{MAGIC, TestSinkState},
        plugins::{Hooks, Host},
        settings::{Store, default_led, rand_hex},
        timers::Timers,
        tools::Tools,
        vpn::Proxy,
        wake::Listener,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    fn test_app() -> (App, std::path::PathBuf, Arc<Mutex<TestSinkState>>) {
        let dir = std::env::temp_dir().join(format!("jarvis-pc-sound-{}", rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store
            .update(|s| -> std::io::Result<()> {
                s.password_hash = bcrypt::hash("secret-pass", 4).unwrap();
                s.ha_bridge_token = "ha-only-token".into();
                Ok(())
            })
            .unwrap();
        let host = Host::new(dir.clone(), Hooks::default());
        let proxy = Proxy::new(store.clone());
        let mic = Mic::new(dir.join("mic.sock"), Box::new(|| 0));
        let player = Player::new(std::path::Path::new(""), Box::new(|| 40), Box::new(|| 1.0));
        let leds = Leds::new(Box::new(default_led));
        let journal = Arc::new(Journal::default());
        let tools = Arc::new(Tools::new(host.clone(), store.clone()));
        let (listener, _) = Listener::new(&dir, &store, false);
        let music = Arc::new(Music::default());
        let timers = Timers::open(dir.join("timers.json"));
        let bio = Arc::new(BioStore::open(&dir));
        let raw_mic = RawMicBuf::new(16000 * 3);
        let engine = Engine::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            host.clone(),
            proxy.clone(),
            mic,
            player,
            leds,
            journal,
            tools,
            listener,
            dir.clone(),
            music,
            timers.clone(),
            bio.clone(),
            raw_mic,
        );
        let app = super::super::Web::new(store, host, proxy, dir.clone(), engine, timers, bio);
        let sink = Arc::new(Mutex::new(TestSinkState::default()));
        app.pc_sound.set_test_sink(sink.clone());
        std::fs::write(dir.join("pc-sound.exe"), b"MZ-FAKE-PE-TEMPLATE").unwrap();
        (app, dir, sink)
    }

    async fn serve(app: App) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = super::super::router(app);
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        (addr, task)
    }

    async fn raw_http(addr: SocketAddr, req: &[u8]) -> Vec<u8> {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(req).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(3), s.read_to_end(&mut out)).await;
        out
    }

    fn status_code(resp: &[u8]) -> u16 {
        let line = resp
            .split(|&b| b == b'\n')
            .next()
            .and_then(|l| std::str::from_utf8(l).ok())
            .unwrap_or("");
        line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
    }

    fn http_body(resp: &[u8]) -> &[u8] {
        resp.windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| &resp[i + 4..])
            .unwrap_or(&[])
    }

    fn chunk_frame(pcm: &[u8]) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(pcm.len() + 2);
        pkt.extend_from_slice(&(pcm.len() as u16).to_le_bytes());
        pkt.extend_from_slice(pcm);
        let mut chunk = format!("{:X}\r\n", pkt.len()).into_bytes();
        chunk.extend_from_slice(&pkt);
        chunk.extend_from_slice(b"\r\n");
        chunk
    }

    async fn open_stream(addr: SocketAddr, auth_header: &str, computer: &str) -> TcpStream {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let head = format!(
            "POST /api/sound/computer HTTP/1.1\r\nHost: {addr}\r\nX-Jarvis: 1\r\n{auth_header}\r\nX-Computer: {computer}\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
        s.write_all(head.as_bytes()).await.unwrap();
        s.write_all(&chunk_frame(&[])).await.unwrap();
        s
    }

    async fn read_status_line(s: &mut TcpStream) -> u16 {
        let mut buf = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut buf))
            .await
            .expect("expected HTTP response")
            .unwrap();
        assert!(n > 0);
        status_code(&buf[..n])
    }

    fn panel_cookie(app: &App) -> String {
        let val = super::super::auth::session_cookie(app, false);
        val.to_str().unwrap().split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn download_stamps_scoped_key_and_reset_kicks_active_stream() {
        let (app, dir, _) = test_app();
        let (addr, server) = serve(app.clone()).await;
        let cookie = panel_cookie(&app);

        // Download app with panel session
        let req = format!(
            "GET /api/sound/computer/app HTTP/1.1\r\nHost: 192.168.2.42:8080\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        );
        let resp = raw_http(addr, req.as_bytes()).await;
        assert_eq!(status_code(&resp), 200);
        let exe = http_body(&resp);
        assert!(exe.starts_with(b"MZ"));
        assert_eq!(&exe[exe.len() - 8..], MAGIC);
        let len = u32::from_le_bytes(exe[exe.len() - 12..exe.len() - 8].try_into().unwrap()) as usize;
        let cfg: serde_json::Value = serde_json::from_slice(&exe[exe.len() - 12 - len..exe.len() - 12]).unwrap();
        let key = cfg["key"].as_str().unwrap().to_string();
        assert!(!key.is_empty());
        assert_eq!(cfg["host"], "192.168.2.42");
        assert_eq!(cfg["port"], 8080);

        // Secret scanner must include pc_sound_key
        assert!(super::super::diagnostics::collect_secrets(&app.store.get()).contains(&key));

        // Scoped key MUST NOT access /api/state or /api/ha/status
        for path in ["/api/state", "/api/ha/status"] {
            let r = raw_http(
                addr,
                format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {key}\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await;
            assert_eq!(status_code(&r), 401, "{path} must reject pc_sound_key");
        }

        // Start active stream with the key
        let mut strm = open_stream(addr, &format!("Authorization: Bearer {key}"), "Pasha-PC").await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(app.pc_sound.status().connected);

        // Reset key -> active stream immediately gets 401
        let del = raw_http(
            addr,
            format!("DELETE /api/sound/computer/key HTTP/1.1\r\nHost: {addr}\r\nX-Jarvis: 1\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await;
        assert_eq!(status_code(&del), 200);
        assert_eq!(read_status_line(&mut strm).await, 401);

        // Old key is now rejected on reconnect
        let mut retry = open_stream(addr, &format!("Authorization: Bearer {key}"), "Pasha-PC").await;
        assert_eq!(read_status_line(&mut retry).await, 401);

        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn auth_lan_only_and_https_only_enforced() {
        let (app, dir, _) = test_app();
        app.store
            .update(|s| -> std::io::Result<()> {
                s.pc_sound_key = "good-pc-key".into();
                Ok(())
            })
            .unwrap();
        let (addr, server) = serve(app.clone()).await;
        let cookie = panel_cookie(&app);

        // No auth -> 401
        let mut s = open_stream(addr, "X-No-Auth: 1", "PC").await;
        assert_eq!(read_status_line(&mut s).await, 401);

        // Wrong Bearer -> 401
        let mut s = open_stream(addr, "Authorization: Bearer wrong", "PC").await;
        assert_eq!(read_status_line(&mut s).await, 401);

        // Valid cookie -> accepted (clean close returns 200)
        let mut s = open_stream(addr, &format!("Cookie: {cookie}"), "Browser-PC").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(app.pc_sound.status().connected);
        s.write_all(b"0\r\n\r\n").await.unwrap();
        assert_eq!(read_status_line(&mut s).await, 200);

        // Non-local ConnectInfo when lan_only = true -> 403
        {
            use axum::body::Body;
            use axum::extract::ConnectInfo;
            use axum::http::Request;
            use tower::ServiceExt;
            let mut req = Request::builder()
                .method("POST")
                .uri("/api/sound/computer")
                .header("x-jarvis", "1")
                .header("authorization", "Bearer good-pc-key")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 12345)));
            let resp = super::super::router(app.clone()).oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }

        // HTTP when https_only = true -> 426
        app.store
            .update(|s| -> std::io::Result<()> {
                s.https_only = true;
                Ok(())
            })
            .unwrap();
        let mut s = open_stream(addr, "Authorization: Bearer good-pc-key", "PC").await;
        assert_eq!(read_status_line(&mut s).await, 426);

        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stream_exceeds_body_limit_rejects_misaligned_times_out_and_replaces_pc() {
        let (app, dir, sink) = test_app();
        app.store
            .update(|s| -> std::io::Result<()> {
                s.pc_sound_key = "stream-key".into();
                Ok(())
            })
            .unwrap();
        app.pc_sound.set_test_read_timeout(Duration::from_millis(250));
        let (addr, server) = serve(app.clone()).await;

        // > 300 KB PCM passes through DefaultBodyLimit::disable() and opens test sink
        let mut s = open_stream(addr, "Authorization: Bearer stream-key", "PC-One").await;
        let block = vec![0x11u8; BLOCK_BYTES];
        for _ in 0..170 {
            s.write_all(&chunk_frame(&block)).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(sink.lock().unwrap().opens >= 1);
        assert!(sink.lock().unwrap().chunks.len() >= 1);
        s.write_all(b"0\r\n\r\n").await.unwrap();
        assert_eq!(read_status_line(&mut s).await, 200);

        // Misaligned packet length -> 400
        let mut bad_s = TcpStream::connect(addr).await.unwrap();
        let head = format!(
            "POST /api/sound/computer HTTP/1.1\r\nHost: {addr}\r\nX-Jarvis: 1\r\nAuthorization: Bearer stream-key\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n\x03\x00abc\r\n"
        );
        bad_s.write_all(head.as_bytes()).await.unwrap();
        assert_eq!(read_status_line(&mut bad_s).await, 400);

        // Heartbeat keeps stream alive, silence triggers 408 timeout
        let mut hb = open_stream(addr, "Authorization: Bearer stream-key", "PC-HB").await;
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            hb.write_all(&chunk_frame(&[])).await.unwrap();
        }
        assert!(app.pc_sound.status().connected);
        assert_eq!(read_status_line(&mut hb).await, 408);

        // Second PC replaces first PC -> first gets 409 Conflict
        app.pc_sound.set_test_read_timeout(Duration::from_secs(5));
        let mut first = open_stream(addr, "Authorization: Bearer stream-key", "PC-First").await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        let mut second = open_stream(addr, "Authorization: Bearer stream-key", "PC-Second").await;
        assert_eq!(read_status_line(&mut first).await, 409);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let st = app.pc_sound.status();
        assert!(st.connected);
        assert_eq!(st.computer, "PC-Second");
        second.write_all(b"0\r\n\r\n").await.unwrap();
        assert_eq!(read_status_line(&mut second).await, 200);

        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
