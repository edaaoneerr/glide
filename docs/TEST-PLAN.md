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

### Mac's own mouse/keyboard → Windows (0.1.32) — ⏳ not tested on hardware yet
- [ ] LG shows Mac, ASUS shows Windows. Move the Mac trackpad/mouse left past the LG edge: the Mac cursor disappears and the Windows cursor appears on the ASUS at the same height; the Mac trackpad, mouse and keyboard now drive Windows.
- [ ] Click, drag, scroll (trackpad two-finger and mouse wheel) and type on Windows with the Mac devices; Turkish characters come out right.
- [ ] Ctrl+Alt+F-key hotkeys typed on the Mac keyboard work in this mode.
- [ ] Move back right past the ASUS edge: the Mac cursor reappears on the LG where it entered; the Mac devices work on the Mac again.
- [ ] While in this mode, touch the Windows mouse: Windows mouse takes over at once, the Mac trackpad works on the Mac again (cursor reappears when moved).
- [ ] Hold a key on the Mac, cross: no stuck key on either side. Quit monkvm on the Mac while crossed: Windows releases everything.
- [ ] Settings → "Mac'in kendi faresi ve klavyesi Windows'a geçsin" off: pushing the edge does nothing.
- [ ] Half-cursor fix: Windows mouse Mac→Windows across the ASUS with the ASUS input switching: no half Mac cursor left at the edge.

### Sound test, mic driver, Windows cursor (0.1.39) — ⏳ not tested on hardware yet
- [ ] Mac panel shows "Sanal mikrofonun yeni sürümü var → Güncelle" (driver now declares AudioServerPlugIn_Network; without it the sandboxed driver could not open its UDP socket, so no voice reached Mac apps). After updating: Ses testi → Giriş → monkvm Mikrofon, speak into the Corsair: "Giriş seviyesi" moves; "3 sn kaydet" plays your voice back.
- [ ] Windows panel: Ses testi → Giriş → Corsair: level moves; "Kendi sesimi dinle" plays it in the headset; "Mac'e giden" shows packets (or a firewall hint).
- [ ] Ses testi → Çıkış → Çal: chime in the selected device (Windows) / Mac output.
- [ ] Windows mouse crosses ASUS → LG (Mac) while the LG leaves Windows: no sliver of the Windows cursor at the ASUS right edge; cursor back to normal when coming back. Kill monkvm.exe while on the Mac: next start restores the cursor.
- [ ] 0.1.46 half cursor root cause (from diag on her hardware: Mac sees LG at 2560..5120 while it shows Windows; park = LG centre; cursor was found pulled back to the ASUS edge): the confine tap no longer touches monkvm's own events or a parked cursor. Self-test: Windows SendInput crossings LG→ASUS→LG ×20, diag.request after each, Mac cursor must be at the park point (3840,720) or hidden every time.

## 0.1.52: Mac microphone bridge

- Mac panel shows "A newer virtual microphone is available": Update with the Mac password.
- Panel → Sound → Microphone "Both": Windows apps keep the headset mic; Mac apps list it
  under the Windows microphone's name (Sound settings → Input).
- Sound test (Mac) → Input: pick the Windows-named microphone, turn on "Hear myself",
  talk: "From Windows" and "Reaching Mac apps" both move and you hear yourself.
- Remote check: create `mictest.request` in the Windows config folder. Windows sends a
  440 Hz tone as the mic for 4 s; `diag-mac.txt` gets a `probe:` line (peak > 0 = works).

## 0.1.58: microphone only while used

- Windows captures the headset mic (and sends packets) only while a Mac app records
  from the virtual microphone; the Mac's keepalive carries that flag. Starts within ~0.5 s.
- The Mac sends no headset-sound packets while it plays nothing.
- Panel: one level meter (Sound test → Input); warnings only when something is wrong.
