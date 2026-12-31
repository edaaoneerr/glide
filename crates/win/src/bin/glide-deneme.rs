//! Hardware trials that decide how Glide wakes the Mac and notices a
//! switched-off monitor.  Changes nothing: no settings, no monitor input.
//! Results go to %APPDATA%\glide\deneme\log.txt.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
#[path = "../blehid.rs"]
#[allow(dead_code)]
mod blehid;
#[cfg(windows)]
#[path = "../ddc.rs"]
#[allow(dead_code)]
mod ddc;
#[cfg(windows)]
#[path = "../displays.rs"]
#[allow(dead_code)]
mod displays;

#[cfg(windows)]
mod lockscreen {
    pub fn is_helper() -> bool {
        false
    }
}

#[cfg(windows)]
fn main() {
    use glide_core::info;
    use std::io::{BufRead, Write};
    use std::time::{Duration, Instant};

    unsafe {
        windows_sys::Win32::System::Console::SetConsoleOutputCP(65001);
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let dir = glide_core::config::config_dir().join("deneme");
    glide_core::logger::init(dir.clone());
    info!("trial start, Glide {}", glide_core::VERSION);

    let ask = |q: &str| -> String {
        print!("{q}");
        let _ = std::io::stdout().flush();
        let mut s = String::new();
        let _ = std::io::stdin().lock().read_line(&mut s);
        let s = s.trim().to_string();
        info!("asked: {q} -> {s:?}");
        s
    };

    println!("Glide denemesi. Hiçbir ayarı değiştirmez.\n");
    loop {
        println!("1 = Monitör denemesi (1,5 dakika)");
        println!("2 = Mac'i Bluetooth ile uyandırma denemesi");
        println!("0 = Çıkış");
        match ask("Seçim: ").as_str() {
            "1" => {
                println!("\nŞimdi sırayla: ASUS'u düğmesinden kapat, 10 saniye bekle, aç.");
                println!("Sonra LG'yi kapat, 10 saniye bekle, aç. Bu pencere kendisi bitecek.\n");
                let t = Instant::now();
                let mut last = String::new();
                while t.elapsed() < Duration::from_secs(90) {
                    let mut line = Vec::new();
                    for d in displays::enumerate() {
                        let q = Instant::now();
                        let power = ddc::ddc_get(&d, 0xD6);
                        let input = ddc::ddc_get(&d, 0x60);
                        let bright = ddc::ddc_get(&d, 0x10);
                        let ms = q.elapsed().as_millis();
                        info!("monitor {} {:?}: power {power:?} input {input:?} brightness {bright:?} ({ms} ms)", d.os.key, d.os.rect);
                        line.push(format!("{}: güç {power:?} parlaklık {bright:?}", d.os.name));
                    }
                    let line = line.join("   ");
                    if line != last {
                        println!("[{:>3} sn] {line}", t.elapsed().as_secs());
                        last = line;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
                println!("Bitti.\n");
            }
            "2" => {
                println!("\nBluetooth açılıyor...");
                let hid = match blehid::BleHid::start(true) {
                    Ok(h) => h,
                    Err(e) => {
                        info!("bluetooth: {e}");
                        println!("Olmadı: {e}\n");
                        continue;
                    }
                };
                println!("Mac'te: Sistem Ayarları > Bluetooth. Bu bilgisayarın adını bul, Bağlan'a bas.");
                println!("Bağlanınca burada yazacak (5 dakika bekler).\n");
                let t = Instant::now();
                while hid.listeners() == 0 && t.elapsed() < Duration::from_secs(300) {
                    std::thread::sleep(Duration::from_millis(500));
                }
                if hid.listeners() == 0 {
                    info!("bluetooth: nobody connected in 5 min");
                    println!("Mac bağlanmadı.\n");
                    continue;
                }
                info!("bluetooth: connected after {} s: {:?}", t.elapsed().as_secs(), hid.listener_ids());
                println!("Mac bağlandı.\n");
                ask("Mac'in ekranına bak ve Enter'a bas: mouse oku kıpırdayacak.");
                info!("nudge awake: {:?}", hid.nudge());
                ask("Kıpırdadı mı? (e/h): ");
                println!("\nÖNCE Mac'te açık işlerini kaydet: LG bağlıyken Mac bazen kendiliğinden kapanıyor.");
                if ask("Kaydettin mi, devam edelim mi? (e/h): ") != "e" {
                    hid.stop();
                    println!("Durduruldu.\n");
                    continue;
                }
                println!("Şimdi Mac'i uyut (Apple menüsü > Uyut) ve 2 dakika bekle.");
                println!("Bu sırada Mac'e ve kendi mouse'una dokunma. Süre dolunca burada yazacak.");
                let t = Instant::now();
                let mut n = hid.listeners();
                while t.elapsed() < Duration::from_secs(120) {
                    let now = hid.listeners();
                    if now != n {
                        info!("bluetooth: listeners {n} -> {now} at {} s", t.elapsed().as_secs());
                        n = now;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                info!("bluetooth: listeners {} after the wait", hid.listeners());
                if ask("\nMac hâlâ uyuyor mu? (e/h): ") == "h" {
                    println!("Mac kendi uyandı, bunu yazdım.\n");
                    info!("the Mac woke by itself (connection alone?)");
                    continue;
                }
                info!("nudge asleep: {:?}", hid.nudge());
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(500));
                    if hid.listeners() > 0 {
                        break;
                    }
                }
                info!("bluetooth: listeners {}", hid.listeners());
                info!("nudge 2: {:?}", hid.nudge());
                if ask("Mouse sinyali gönderildi. Mac uyandı mı? (e/h): ") != "e" {
                    info!("shift: {:?}", hid.tap_shift());
                    ask("Klavye sinyali de gönderildi. Şimdi uyandı mı? (e/h): ");
                }
                hid.stop();
                println!("Bitti.\n");
            }
            "0" => break,
            _ => {}
        }
    }
    println!("Kayıt: {}", dir.join("log.txt").display());
}
