# Test planı ve durum

Durum: ✅ geçti (otomatik) · ⏳ fiziksel donanım gerekli, henüz yapılmadı · ❌ başarısız

## Otomatik (donanımsız) testler — `cargo test -p monkvm-core`

| Test | Durum |
|---|---|
| F1–F7, F11, F12 tablosu: 4 başlangıç düzeni × 2 kontrol × 2 cursor monitörü için kaynak + kontrol sonucu | ✅ |
| Dinamik kontrol hiçbir zaman görünür monitörü olmayan bilgisayara gitmez | ✅ |
| F3 düzeni: ASUS(Win) → sağ kenar → LG(Mac) ve geri, orantılı giriş | ✅ |
| F4 düzeni: LG(Win) → sol kenar → ASUS(Mac) ve geri, orantılı giriş | ✅ |
| Mac'in kendi ekran dizilimi fizikselden farklıyken bile doğru komşu | ✅ |
| Farklı çözünürlük/ölçekte orantılı giriş | ✅ |
| Görünmeyen masaüstü: Windows ClipCursor dikdörtgeni, Mac park noktası | ✅ |
| Mac bağlı değilken Mac'i gösteren monitör = duvar, kontrol Windows'a | ✅ |
| MacBook dahili ekranı fiziksel yerleşimde | ✅ |
| Doğrulanmış DDC değerleri (LG 0xF4/208/144 @0x50, ASUS 0x60/18/15) korunuyor | ✅ |
| Türkçe Q fiziksel tuşlarının Mac tuş kodlarına benzersiz eşlenmesi, AltGr → Option | ✅ |
| Şifreli bağlantı: el sıkışma, 200 KB pano, yanlış anahtar reddi | ✅ |
| Windows derlemesi (x86_64), macOS tip kontrolü (arm64 + x86_64) | ✅ |

## Fiziksel donanım testleri (Windows PC + MacBook + iki monitör)

Hepsi ⏳ — **henüz yapılmadı**, başarılı sayılmaz.

### 1. Monitör girişi
- [ ] `monkvm --diag`: LG ve ASUS EDID ile bulunuyor, winddc numaraları doğru
- [ ] `monkvm --switch ASUS mac` / `win` (dxva2)
- [ ] `monkvm --switch LG mac` / `win` (NVAPI, winddc'siz)
- [ ] Giriş değişince LG 540 Hz / 720 Hz Dual-Mode, HDR, G-SYNC durumu aynı kalıyor
- [ ] Monitör tuşuyla elle değiştirme algılanıyor (ASUS: DDC okuma; LG: hotplug)

### 2. Kısayollar (Windows'tan ve Mac kontroldeyken; ayrıca MacBook klavyesinden)
- [ ] F1  - [ ] F2  - [ ] F3  - [ ] F4  - [ ] F5  - [ ] F6  - [ ] F7  - [ ] F11  - [ ] F12
- [ ] Tek basışta çalışıyor; Ctrl/Alt Windows'ta takılı kalmıyor
- [ ] AltGr ile yazılan karakterler kısayol tetiklemiyor

### 3. Cursor
- [ ] F3 düzeni: ASUS→LG sağa, LG→ASUS sola geçiş
- [ ] F4 düzeni: LG→ASUS sola, ASUS→LG sağa geçiş
- [ ] Giriş yüksekliği çıkışla orantılı
- [ ] Geçişte cursor hemen görünüyor, titreme/sıçrama yok
- [ ] Görünmeyen masaüstüne gitmiyor (Windows ve Mac trackpad)
- [ ] Geçiş gecikmesi (log: "control -> Mac", RTT)
- [ ] Sürükleme sırasında geçiş yapılmıyor

### 4. Klavye/fare
- [ ] Türkçe karakterler, AltGr/Option karakterleri, Caps Lock
- [ ] Kısayol kombinasyonları (Cmd+C/V, Cmd+Tab), F tuşları, ok tuşları
- [ ] Sol/sağ/orta tık, çift/üçlü tık, sürükle, yatay/dikey kaydırma, yan tuşlar
- [ ] Medya tuşları (ses, oynat)
- [ ] Yüksek polling (4–8 kHz) fare ile akıcılık
- [ ] Pano senkronizasyonu iki yönde

### 5. Bağlantı / güvenilirlik
- [ ] Ağ kablosu/Wi-Fi kesilince kontrol Windows'a dönüyor, tuş takılmıyor
- [ ] Otomatik yeniden bağlanma
- [ ] Mac uyku/uyanma, Windows uyku/uyanma
- [ ] İki bilgisayarın yeniden başlatılması + otomatik başlatma
- [ ] Yanlış anahtarlı cihaz bağlanamıyor

### 6. Performans (uygulama açık/kapalı, `tools/perf.ps1` + PresentMon/CapFrameX)
- [ ] FPS, 1% low, frametime
- [ ] CPU, GPU, RAM, VRAM, ağ
- [ ] Input latency (NVIDIA Reflex analyzer veya LDAT varsa)

## Open source branch (generic setup, new panel) — ⏳ not tested on hardware yet

Existing install (config.toml already there) must behave exactly as before:
- [ ] Update from v0.1.25: monitors, hotkeys, LG/ASUS switching unchanged
- [ ] Windows `config.toml` and Mac `config.toml` still contain `primary = "..."` (if it was missing, it is learned once while both monitors are visible)
- [ ] Panel: four tabs, settings no longer overlap the headset buttons
- [ ] Monitors tab: IDs listed one under another; dragging a monitor saves x/y and crossing follows the new layout
- [ ] Hotkeys tab: record keys, change actions, add, delete
- [ ] Language EN/TR and theme light/dark on both panels and native menus
- [ ] Mac: Connect by address (IP + pasted key) without Terminal

Fresh install (rename/move `%APPDATA%\monkvm` aside first):
- [ ] First start creates monitors from what Windows sees (names, layout, current input)
- [ ] Read monitor inputs lists the inputs; picking the Mac input makes switching work
- [ ] LG gets the alternate protocol automatically
