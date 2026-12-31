//! Hardware trials: does Bluetooth wake the Mac?  (`--monitor`: how does a
//! switched-off monitor look?)  Changes nothing: no settings, no monitor input.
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

    if std::env::args().any(|a| a == "--monitor") {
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
        println!("Bitti.");
        return;
    }

    // Two questions, answered apart: does the Bluetooth connection itself
    // wake the Mac, or a mouse move over it?
    //  A: the Mac sleeps while connected; nothing is sent, then a mouse move.
    //  B: the Mac sleeps unconnected; the PC only appears, then a mouse move.
    // The Mac's own log (pmset -g log) has the exact wake reasons; the times
    // here tell which step caused them.
    let wait = |hid: Option<&blehid::BleHid>, secs: u64, what: &str| {
        let t = Instant::now();
        let mut n = u32::MAX;
        while t.elapsed() < Duration::from_secs(secs) {
            let now = hid.map_or(0, |h| h.listeners());
            if now != n {
                info!("{what}: {now} listener(s) at {} s", t.elapsed().as_secs());
                n = now;
            }
            print!("\r{:>4} saniye kaldı ", secs - t.elapsed().as_secs().min(secs));
            let _ = std::io::stdout().flush();
            std::thread::sleep(Duration::from_millis(500));
        }
        print!("\r                    \r");
        info!("{what}: over");
    };
    // Mouse, then keyboard.  `woke` = answers of the person.
    let signals = |hid: &blehid::BleHid| {
        info!("mouse move: {:?}", hid.nudge());
        std::thread::sleep(Duration::from_secs(5));
        info!("mouse move again: {:?}, {} listener(s)", hid.nudge(), hid.listeners());
        println!("Fare hareketi gönderildi.");
        if ask("Mac'in ekranı açıldı mı? (e/h): ") != "e" {
            info!("shift: {:?}, {} listener(s)", hid.tap_shift(), hid.listeners());
            std::thread::sleep(Duration::from_secs(5));
            println!("Klavye tuşu da gönderildi.");
            ask("Şimdi açıldı mı? (e/h): ");
        }
    };
    let start = || match blehid::BleHid::start(true) {
        Ok(h) => Some(h),
        Err(e) => {
            info!("bluetooth: {e}");
            println!("Olmadı: {e}");
            None
        }
    };
    let trial = || {
        println!("Glide denemesi: Mac'i Bluetooth ile uyandırma. Hiçbir ayarı değiştirmez.");
        println!("\nÖNCE Mac'teki açık işlerini kaydet.");
        if ask("Kaydettin mi? (e/h): ") != "e" {
            println!("Tamam, kaydedince tekrar aç.");
            return;
        }
        println!("\n--- Hazırlık ---\nBluetooth açılıyor...");
        let Some(hid) = start() else { return };
        println!("Mac'te Sistem Ayarları > Bluetooth'u aç, bu bilgisayarı bul, Bağlan'a bas.");
        println!("İki tarafta da soru çıkarsa kabul et. Bağlanınca burada yazacak (5 dakika bekler).");
        let t = Instant::now();
        while hid.listeners() == 0 && t.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(500));
        }
        if hid.listeners() == 0 {
            info!("bluetooth: nobody connected in 5 min");
            println!("Mac bağlanmadı. Deneme burada bitti, bu da bir sonuç.");
            return;
        }
        info!("bluetooth: connected after {} s: {:?}", t.elapsed().as_secs(), hid.listener_ids());
        ask("Mac bağlandı. Mac'in ekranına bakarken Enter'a bas, ok biraz kıpırdayacak: ");
        for _ in 0..8 {
            info!("nudge awake: {:?}", hid.nudge());
            std::thread::sleep(Duration::from_millis(250));
        }
        ask("Kıpırdadı mı? (e/h): ");

        println!("\n--- 1. bölüm: Mac bağlıyken uyuyor ---");
        ask("Mac'i uyut (elma menüsü > Uyut), hemen sonra burada Enter'a bas: ");
        println!("90 saniye bekle. Mac'e hiç dokunma. Bu sırada hiçbir şey göndermiyorum.");
        wait(Some(&hid), 90, "A, asleep, nothing sent");
        if ask("Mac'in ekranı kendiliğinden açıldı mı? (e/h): ") == "e" {
            println!("Tamam, yazdım.");
        } else {
            signals(&hid);
        }

        println!("\n--- 2. bölüm: Mac bağlı değilken uyuyor ---");
        hid.stop();
        drop(hid);
        info!("service withdrawn");
        ask("Mac uyanık değilse uyandır, sonra tekrar uyut. Hemen sonra Enter'a bas: ");
        println!("60 saniye bekle. Bluetooth şu an kapalı gibi, Mac'e dokunma.");
        wait(None, 60, "B, asleep, not offered");
        if ask("Mac'in ekranı kendiliğinden açıldı mı? (e/h): ") == "e" {
            println!("Bu, Bluetooth'tan olmadı. Bu bölümü burada bırakıyorum.");
            return;
        }
        let Some(hid) = start() else { return };
        info!("service offered again");
        println!("Şimdi sadece bağlantıyı açtım, fare hareketi yok. 60 saniye bekle.");
        wait(Some(&hid), 60, "B, connection only");
        if ask("Mac'in ekranı açıldı mı? (e/h): ") != "e" {
            signals(&hid);
        }
        hid.stop();
    };
    trial();
    info!("trial end");
    ask("\nBitti, teşekkürler. Kapatmak için Enter'a bas: ");
}
