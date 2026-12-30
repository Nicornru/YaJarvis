//! Какая это колонка: по дереву устройств и настройкам Алисы.

use std::sync::OnceLock;

pub use jarvis_station::model::{Model, detect};

pub fn station_model() -> &'static Model {
    static M: OnceLock<Model> = OnceLock::new();
    M.get_or_init(|| {
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        // тип устройства Алисы (quasar.cfg: "deviceType") — запасной признак
        let cfg = read("/system/vendor/quasar/quasar.cfg");
        let product = cfg
            .find("\"deviceType\"")
            .and_then(|i| {
                let rest = &cfg[i + 12..];
                let rest = &rest[rest.find(':')? + 1..];
                let rest = &rest[rest.find('"')? + 1..];
                Some(rest[..rest.find('"')?].to_string())
            })
            .filter(|s| !s.is_empty())
            .or_else(android_product)
            .unwrap_or_default();
        detect(
            &read("/proc/device-tree/compatible"),
            &read("/proc/device-tree/amlogic-dt-id"),
            &product,
            &read("/proc/device-tree/model"),
        )
    })
}

fn parse_build_prop(text: &str) -> Option<String> {
    for key in [
        "ro.product.model=",
        "ro.yndx.quasar.platform=",
        "ro.product.device=",
        "ro.product.name=",
    ] {
        if let Some(val) = text
            .lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_string());
        }
    }
    None
}

fn android_product() -> Option<String> {
    for path in ["/system/build.prop", "/vendor/build.prop", "/odm/build.prop"] {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Some(val) = parse_build_prop(&text)
        {
            return Some(val);
        }
    }
    if std::path::Path::new("/system/bin/getprop").is_file() {
        for key in [
            "ro.product.model",
            "ro.yndx.quasar.platform",
            "ro.product.device",
            "ro.product.name",
        ] {
            if let Ok(out) = std::process::Command::new("/system/bin/getprop").arg(key).output()
                && out.status.success()
            {
                let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !val.is_empty() {
                    return Some(val);
                }
            }
        }
    }
    None
}

pub fn is_android() -> bool {
    static ANDROID: OnceLock<bool> = OnceLock::new();
    *ANDROID.get_or_init(|| {
        std::path::Path::new("/system/build.prop").is_file()
            && std::path::Path::new("/system/bin/media").is_file()
    })
}

/// Android-колонка на базе `com.yandex.io.sdk` (Станция Макс, Дуо Макс), где нет `/system/vendor/quasar/maind`.
/// На Станции 1 (`tulip-d1`, Android 6) `maind` и `quasar.cfg` есть — там `is_android_iosdk() == false`.
pub fn is_android_iosdk() -> bool {
    static IOSDK: OnceLock<bool> = OnceLock::new();
    *IOSDK.get_or_init(|| {
        is_android() && !std::path::Path::new("/system/vendor/quasar/maind").is_file()
    })
}

/// Use only a percentage actually published by the battery driver. Never
/// infer charge from voltage, attached Bluetooth devices or previous readings.
pub fn battery_percent(model: &str) -> Option<u8> {
    if model != "mini3pro" { return None; }
    #[cfg(target_os = "linux")]
    if let Some(charge) = crate::cradle::current() { return Some(charge.level); }
    read_capacity(std::path::Path::new("/sys/class/power_supply"))
}

fn read_capacity(root: &std::path::Path) -> Option<u8> {
    std::fs::read_dir(root).ok()?.flatten().find_map(|e| {
        let path = e.path();
        let attr = |name| std::fs::read_to_string(path.join(name)).ok().map(|s| s.trim().to_owned());
        if attr("type")? != "Battery" || attr("scope").as_deref() == Some("Device")
            || attr("present").as_deref() == Some("0") { return None; }
        attr("capacity")?.parse::<u8>().ok().filter(|v| *v <= 100)
    })
}

pub fn charger_connected() -> Option<bool> {
    #[cfg(target_os = "linux")]
    { crate::cradle::current().map(|charge| charge.plugged) }
    #[cfg(not(target_os = "linux"))]
    { None }
}

pub fn has_battery() -> bool {
    station_model().id == "mini3pro"
}

pub fn request_battery() -> (Option<u8>, Option<bool>) {
    if !has_battery() { return (None, None); }
    #[cfg(target_os = "linux")]
    if let Some(charge) = crate::cradle::request() {
        return (Some(charge.level), Some(charge.plugged));
    }
    (read_capacity(std::path::Path::new("/sys/class/power_supply")), None)
}

pub fn battery_status() -> String {
    match request_battery() {
        (Some(v), Some(true)) => format!("Заряд аккумулятора {v}%. Питание подключено."),
        (Some(v), _) => format!("Заряд аккумулятора {v}%."),
        _ => "Колонка сейчас не сообщает заряд аккумулятора.".into(),
    }
}

pub fn asks_battery(text: &str) -> bool {
    let cmd = crate::fastcmd::strip_lead(&crate::fastcmd::norm_text(text));
    let cmd = cmd.trim_start_matches("скажи ").replace("дополнительного аккумулятора", "аккумулятора")
        .replace("внешнего аккумулятора", "аккумулятора");
    matches!(cmd.as_str(),
        "сколько заряда" | "сколько осталось заряда" | "какой заряд" | "заряд батареи" |
        "какой заряд батареи" | "сколько заряда осталось" | "какой заряд аккумулятора" |
        "уровень заряда" | "уровень заряда аккумулятора" | "заряд аккумулятора" |
        "какой уровень заряда" | "какой уровень заряда аккумулятора" | "сколько заряда аккумулятора" |
        "сколько заряда у аккумулятора" | "сколько заряда осталось в аккумуляторе" |
        "сколько процентов заряда" | "сколько процентов осталось" | "сколько процентов заряда осталось" |
        "какой заряд у колонки" | "заряд колонки" | "какой заряд колонки" | "сколько зарядки осталось" |
        "какой заряд у аккумулятора" | "уровень заряда батареи" | "сколько процентов заряда аккумулятора" |
        "на сколько ты заряжен" | "насколько ты заряжен" | "сколько у тебя заряда" |
        "сколько у тебя осталось заряда" | "сколько осталось заряда аккумулятора" |
        "сколько осталось зарядки" | "сколько аккумулятор" | "сколько заряда осталось у тебя" |
        "сколько процентов осталось на аккумуляторе" | "сколько процентов заряда у тебя")
}

#[test]
fn detects_android_max_from_build_prop() {
    let prop = "ro.build.id=PQ2A\nro.product.model=yandexstation_2\n";
    let product = parse_build_prop(prop).unwrap();
    assert_eq!(product, "yandexstation_2");
    let model = detect("amlogic, g12a", "g12a_s905x2_rev376f", &product, "Amlogic");
    assert_eq!(model.id, "max");
    assert_eq!(model.name, "Яндекс Станция Макс");
}

#[test]
fn detects_duomax_and_station1_from_build_prop() {
    let duo_model = parse_build_prop("ro.product.model=yandexstation_duo\n").unwrap();
    assert_eq!(detect("", "", &duo_model, "").id, "duomax");
    let duo_plat = parse_build_prop("ro.yndx.quasar.platform=chiron\n").unwrap();
    assert_eq!(detect("", "", &duo_plat, "").id, "duomax");
    let st1 = parse_build_prop("ro.product.device=tulip-d1\n").unwrap();
    assert_eq!(detect("", "", &st1, "").id, "station1");
}

#[test]
fn battery_questions_are_scoped_to_the_speaker() {
    for s in ["Сколько осталось заряда аккумулятора?", "Скажи, насколько ты заряжен?", "Какой заряд дополнительного аккумулятора?"] {
        assert!(asks_battery(s), "{s}");
    }
    for s in ["Какой заряд у телефона?", "Поставь пылесос на зарядку", "Сколько осталось времени?"] {
        assert!(!asks_battery(s), "{s}");
    }
}

#[test]
fn battery_is_present_and_in_range() {
    let root = std::env::temp_dir().join(crate::settings::rand_hex(10));
    let bat = root.join("battery");
    std::fs::create_dir_all(&bat).unwrap();
    std::fs::write(bat.join("type"), "Battery").unwrap();
    for (val, expected) in [("101",None), ("-1",None), ("73",Some(73))] {
        std::fs::write(bat.join("capacity"), val).unwrap();
        assert_eq!(read_capacity(&root),expected);
    }
    std::fs::write(bat.join("present"), "0").unwrap();
    assert_eq!(read_capacity(&root),None);
    std::fs::remove_dir_all(root).unwrap();
}
