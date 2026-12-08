# monkvm

**Fiziksel monitörleri temel alan, Windows + macOS için yazılım KVM.**
İmleci bir monitöre götür; klavye, fare ve istersen monitörün girişi, o
monitörün gösterdiği bilgisayara geçer.

[English README](README.md) · [İndir](https://github.com/edaaoneerr/monkvm/releases/latest) · [Uyumluluk](docs/COMPATIBILITY.md) · [Katkı](CONTRIBUTING.md)

<p>
<img src="docs/media/panel-home-tr-light.png" width="260" alt="Panel: ana">
<img src="docs/media/panel-monitors-tr-light.png" width="260" alt="Panel: monitörler">
<img src="docs/media/panel-hotkeys-en-dark.png" width="260" alt="Panel: kısayollar">
</p>

## Synergy / Deskflow / Barrier'dan farkı ne?

Synergy tarzı araçlar *bilgisayarları* yan yana dizer ("Mac PC'nin sağında").
Aynı monitörler iki bilgisayara da takılıyken ve girişleri değiştirdiğinde bu
bozulur: "sağdaki" ekran artık öbür bilgisayarı gösterir ve imleç göremediğin
bir masaüstüne gider. monkvm **masandaki fiziksel monitörleri** (EDID
kimliğiyle) ve her birinin o an hangi bilgisayarı gösterdiğini takip eder.
İmleç, komşu monitör hangi bilgisayarı gösteriyorsa oraya, aynı fiziksel
yükseklikte geçer ve ekranda olmayan bir masaüstüne hiç girmez. Kısayollar
monitör girişlerini de DDC/CI ile değiştirebilir: tek tuşla "iki monitör PC'de"
düzeninden "sol PC, sağ Mac" düzenine geçilir, klavye ve fare de takip eder.
Ayrıca kulaklık sesini ve mikrofonu bilgisayarlar arasında taşır; Synergy
tarzı araçlarda bu yok.

## Özellikler

- **Monitöre göre imleç geçişi**: karışık düzenlerde (sol monitör Windows, sağ
  Mac) ve elle ya da kısayolla değiştirdiğin her girişte çalışır.
- **DDC/CI ile giriş değiştirme** (standart VCP 0x60). Standart komutu
  dinlemeyen LG monitörler için NVIDIA I2C üzerinden LG alternatif protokolü.
- **Kısayollar** (varsayılan Ctrl+Alt+F1…F12, panelden değiştirilebilir).
- **Kulaklık paylaşımı**: Mac sesi PC'deki kulaklıkta, kulaklık mikrofonu
  Mac'te sanal mikrofon olarak.
- **Pano**: metin ve görüntü, iki yönde.
- **6 haneli kodla eşleşme**, uçtan uca şifreleme (Noise NNpsk0).
- **Oyunlara dokunmaz**: PC kontroldeyken fare hook'u yok, sadece bir monitör
  Mac'i gösterirken raw input, fare hareketleri en fazla 1000 Hz'e toplanır,
  ekran yakalama yok, görüntü yoluna (HDR, VRR, yüksek Hz) dokunulmaz.
- **Tepsi / menü çubuğu paneli**: monitör yerleşimi (sürükle-bırak), giriş
  seçimi, kısayol düzenleyici, Türkçe/İngilizce, açık/koyu tema.
- **Uygulama içi güncelleme** (Windows ve macOS): test sürümleri için Beta kanalı, istenen eski sürüme tek tıkla dönüş.

## Kurulum

### Windows (klavye ve farenin bağlı olduğu bilgisayar)
1. [Releases](https://github.com/edaaoneerr/monkvm/releases/latest)'ten
   `monkvm.exe`'yi indir ve çalıştır. Henüz kod imzası yok: SmartScreen'de
   *Ek bilgi → Yine de çalıştır*.
2. Kendini kullanıcına kurar, tepside açılır, monitörleri algılar, mevcut
   girişlerini DDC/CI ile okur ve `%APPDATA%\monkvm\config.toml`'u yazar.
3. Güvenlik duvarı sorarsa **özel ağlarda** izin ver (TCP 24810).
4. Paneli aç (tepsi simgesine tıkla) → **Monitörler**: monitörleri masandaki
   gibi sürükle, her monitörde Mac'in takılı olduğu girişi seç.

### macOS
1. `monkvm-mac.zip`'i indir, aç, `monkvm.app`'i Programlar'a taşı ve çalıştır.
2. **Sistem Ayarları → Gizlilik ve Güvenlik → Erişilebilirlik** izni ver.
3. Menü çubuğu simgesine tıkla: PC'n *Windows'a bağlan* altında görünür →
   **Eşleş**, sonra Windows'ta aynı 6 haneli kodu onayla.
   Bulamazsa (farklı alt ağ, VPN) *Adresle bağlan*: Windows'ta Ayarlar →
   Eşleştirme anahtarını kopyala, Mac'te PC'nin IP'sini yaz ve **Anahtarı
   yapıştır ve bağlan**'a bas. Terminal gerekmez.
4. İstersen sanal mikrofonu panelden kur (Ana → Ses).
5. Türkçe Q klavye için Mac'in giriş kaynağını **Türkçe Q** yap.

## Varsayılan kısayollar (iki monitör)

| Kısayol | Sol monitör | Sağ monitör | Klavye/fare |
|---|---|---|---|
| Ctrl+Alt+F1 | Windows | Windows | Windows |
| Ctrl+Alt+F2 | Mac | Mac | Mac |
| Ctrl+Alt+F3 | Windows | Mac | imleci takip eder |
| Ctrl+Alt+F4 | Mac | Windows | imleci takip eder |
| Ctrl+Alt+F5 | – | değiştir | imleci takip eder |
| Ctrl+Alt+F6 | değiştir | – | imleci takip eder |
| Ctrl+Alt+F7 | değiştir | değiştir | imleci takip eder |
| Ctrl+Alt+F11 | – | – | Windows (acil durum tuşu, her zaman çalışır) |
| Ctrl+Alt+F12 | – | – | Mac |

**İmleci takip eder:** iki monitör aynı bilgisayardaysa kontrol oraya geçer.
Karışık düzende imleç bulunduğu fiziksel monitörde kalır ve kontrol o
monitörün yeni kaynağına geçer.

## Henüz yapamadıkları

- **Linux** ve **ikiden fazla bilgisayar** yok (Deskflow, Input Leap, Lan Mouse
  yapıyor). Yardım istiyoruz: [good first issue'lar](https://github.com/edaaoneerr/monkvm/labels/good%20first%20issue).
- Klavye ve fare **Windows**'a bağlı olmalı.
- **Giriş değiştirmek DDC/CI ister.** Yoksa (bazı TV'ler, bazı dock'lar,
  menüden kapatılmış DDC) monkvm yine normal yazılım KVM olarak çalışır:
  monitörü kendi tuşuyla değiştirirsin, imleç takip eder.
- Bilgisayarlar arası dosya sürükle-bırak yok.
- Windows sürümleri henüz kod imzalı değil.

## Sorun giderme

- Kayıtlar: `%APPDATA%\monkvm\log.txt`, Mac'te `~/Library/Application Support/monkvm/log.txt`.
- Panel → Ayarlar → *Teşhis raporu*: ekranlar, DDC okumaları, gecikme, sayaçlar.
- Acil durum: Ctrl+Alt+F11 klavye/fareyi her durumda Windows'a döndürür.
  Bağlantı koparsa kendiliğinden Windows'a döner.
- Mevcut kurulumunu yedeklemek: `tools/backup-current-setup.ps1` (Windows),
  `tools/backup-mac.sh` (Mac).

## Lisans

[MIT](LICENSE).
