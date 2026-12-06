# monkvm — fiziksel monitör merkezli yazılım KVM (Windows + macOS)

Klavye ve fare Windows'a bağlı. monkvm bilgisayarları "sağda/solda" diye
yerleştirmez: **fiziksel monitörleri** (EDID kimliğiyle: LG `GSM5CEC`, ASUS
`AUS2723`) ve her birinin o an **hangi bilgisayarı gösterdiğini** takip eder.
Cursor bir monitörün kenarına geldiğinde, fiziksel komşu monitör hangi
bilgisayarı gösteriyorsa oraya, aynı oranda (aynı fiziksel yükseklikte) geçer.
Başka bilgisayarı gösteren monitördeki "görünmeyen masaüstüne" cursor hiç girmez.

## Bileşenler

| Parça | Açıklama |
|---|---|
| `crates/core` | Monitör modeli + yönlendirme, ayarlar, protokol, Noise şifreli bağlantı, tuş eşlemesi (platformdan bağımsız, birim testli) |
| `crates/win` → `monkvm.exe` | Windows (ana bilgisayar): hook/raw input, ClipCursor, DDC/CI (dxva2) + NVAPI I2C (LG alt protokol), tepsi simgesi, pano, yerleşim düzenleyici |
| `crates/mac` → `monkvm.app` | macOS (ajan): CGEvent ile giriş, menü çubuğu, ekran algılama, Mac klavyesi için kısayollar |

## Performans tasarımı

* Windows yerel kontrolde **fare hook'u yoktur**. Fiziksel fare hareketi hiç
  yeniden üretilmez/geciktirilmez.
* Her iki monitör Windows'tayken (ör. oyun) uygulama fare olaylarını **hiç
  almaz** (raw input kaydı kaldırılır). Sadece klavye LL hook'u (kısayollar)
  kalır; ağ trafiği sadece Mac bağlıyken 2 paket/sn kalp atışıdır.
* Bir monitör Mac'i gösterirken kenar takibi için asenkron raw input kullanılır
  (imleci/oyunu geciktiremez).
* Mac kontroldeyken hareket 8 kHz farelerde bile toplanıp en fazla
  `max_move_rate_hz` (varsayılan 1000) pakete indirilir, hiçbir delta kaybolmaz.
* Ekran yakalama/video yok. DDC okuma yoklaması varsayılan **kapalı**
  (I2C yoklaması bazı NVIDIA sistemlerinde takılma yapabildiği için); kaynak
  değişikliği ekran olaylarında (hotplug) algılanır.
* Görüntü yoluna (HDR, VRR/G-SYNC, 540/720 Hz) hiç dokunulmaz: yalnızca DDC
  giriş komutu gönderilir.

## Kurulum

### Windows
1. `monkvm.exe`'yi bir klasöre koy (ör. `C:\Tools\monkvm\`), çalıştır.
   İlk çalıştırmada `%APPDATA%\monkvm\config.toml` senin donanımına göre oluşur
   ve rastgele eşleştirme anahtarı üretilir.
2. Tepsi menüsü → **Eşleştirme anahtarını kopyala**.
3. Önerilen: yönetici PowerShell'de bir kez `monkvm.exe --install-task`
   (oturum açılışında yüksek yetkiyle başlar; yönetici pencereleri öndeyken de
   klavye çalışır). Ya da tepsi → *Windows açılışında başlat*.
4. Windows Güvenlik Duvarı ilk açılışta soracak: **Özel ağ** için izin ver
   (TCP 24810).

### macOS
1. `monkvm.app`'i Programlar'a taşı. İmzasız (ad-hoc) olduğundan ilk açılışta
   sağ tık → Aç.
2. Terminal: `/Applications/monkvm.app/Contents/MacOS/monkvm-mac --set-key <ANAHTAR>`
   (Windows IP'si farklıysa `--set-host 192.168.1.12:24810`).
3. Aç; **Sistem Ayarları → Gizlilik ve Güvenlik → Erişilebilirlik**'te monkvm'e izin ver.
4. Mac'in giriş kaynağını **Türkçe Q** yap. Tuşlar fiziksel konumla gider,
   karakterleri Mac'in kendi düzeni üretir (ğüşiöç, AltGr→Option karakterleri).

## Kısayollar (varsayılan, `config.toml` → `[[hotkey]]`)

| Kısayol | LG | ASUS | Klavye/fare |
|---|---|---|---|
| Ctrl+Alt+F1 | Windows | Windows | Windows |
| Ctrl+Alt+F2 | Mac | Mac | Mac |
| Ctrl+Alt+F3 | Mac | Windows | Dinamik |
| Ctrl+Alt+F4 | Windows | Mac | Dinamik |
| Ctrl+Alt+F5 | değiştir | aynı | Dinamik |
| Ctrl+Alt+F6 | aynı | değiştir | Dinamik |
| Ctrl+Alt+F7 | değiştir | değiştir | Dinamik |
| Ctrl+Alt+F11 | — | — | Windows |
| Ctrl+Alt+F12 | — | — | Mac |

**Dinamik:** iki monitör aynı bilgisayardaysa kontrol oraya geçer. Karışık
düzende cursor bulunduğu *fiziksel monitörde* kalır ve kontrol o monitörün yeni
kaynağına geçer; o monitör artık görünür değilse en yakın görünür monitöre
taşınır.

Klavye Windows'a bağlı olduğundan kısayollar Mac kontroldeyken de aynen
çalışır (Windows'ta yakalanır, Mac'e iletilmez). MacBook klavyesinden de aynı
kısayollar çalışır. Özelleştirme örnekleri:

```toml
[[hotkey]]
keys = "XButton2"          # fare ileri tuşu
control = "mac"

[[hotkey]]
keys = "F13"               # makro tuşu
sources = { LG = "toggle" }
control = "dynamic"
```

## Monitör giriş değiştirme

Doğrulanmış değerler değiştirilmeden kullanılır:

* LG: NVAPI I2C, VCP `0xF4`, kaynak adresi `0x50`: Windows=208, Mac=144
  (winddc `input-alt` ile bayt bayt aynı çerçeve).
* ASUS: DDC/CI VCP `0x60`: Windows=18, Mac=15.

Her monitör için yedek yöntem olarak mevcut `winddc.exe` komutu tanımlıdır;
`--display` numarası sabit değildir, her seferinde EDID'den bulunur.
Test için: `monkvm.exe --switch LG mac`, `monkvm.exe --diag`.

## Sorun giderme

* Kayıtlar: `%APPDATA%\monkvm\log.txt`, Mac'te `~/Library/Application Support/monkvm/log.txt`.
* Tepsi → *Teşhis raporu*: ekranlar, DDC okumaları, CPU/RAM, gecikme (RTT), sayaçlar.
* Acil durum: Ctrl+Alt+F11 her durumda klavye/fareyi Windows'a döndürür (ağa
  veya başka bir iş parçacığına bağlı değildir). Bağlantı koparsa otomatik olarak
  Windows'a döner.
