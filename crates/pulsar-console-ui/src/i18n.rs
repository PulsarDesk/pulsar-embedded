//! UI languages. The screens are written in English; [`tr`] looks a string up in the table of
//! the language shown and falls back to the English text, so a string that is not in a table
//! (a host name, a reason from the app) passes through unchanged.
//!
//! Templates mark their values with `{}` (filled in order) or `{0}`, `{1}`… (filled by
//! position, for languages that put them in another order); [`trf`] fills them.

use crate::types::Language;

/// `en` in `lang`, or `en` itself when the table has no entry for it.
pub(crate) fn tr(lang: Language, en: &str) -> &str {
	let table: &[(&str, &str)] = match lang {
		Language::Turkish => TURKISH,
		Language::Russian => crate::i18n_ru::RUSSIAN,
		Language::Kazakh => crate::i18n_kk::KAZAKH,
		Language::English | Language::Auto => return en,
	};
	match table.binary_search_by(|(k, _)| (*k).cmp(en)) {
		Ok(i) => table[i].1,
		Err(_) => {
			if RECORD.load(std::sync::atomic::Ordering::Relaxed) {
				MISSES.lock().unwrap().insert(en.to_string());
			}
			en
		}
	}
}

static RECORD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MISSES: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// For tests and the snapshot tool: from now on remember every text looked up that has no translation
/// (host names and other data pass through too, so the caller filters).
#[doc(hidden)]
pub fn record_misses() {
	RECORD.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The texts without a translation seen since [`record_misses`].
#[doc(hidden)]
pub fn misses() -> Vec<String> {
	MISSES.lock().unwrap().iter().cloned().collect()
}

/// The template `en` in `lang`, with its placeholders filled from `args`.
pub(crate) fn trf(lang: Language, en: &str, args: &[&str]) -> String {
	fill(tr(lang, en), args)
}

/// Replaces `{}` (the next value) and `{N}` (value N) in `t`. A placeholder without a value
/// is left out; any other brace is kept.
fn fill(t: &str, args: &[&str]) -> String {
	let mut out = String::with_capacity(t.len() + 16);
	let mut next = 0;
	let mut rest = t;
	while let Some(open) = rest.find('{') {
		out.push_str(&rest[..open]);
		let after = &rest[open + 1..];
		match after.find('}') {
			Some(close) if after[..close].bytes().all(|b| b.is_ascii_digit()) => {
				let idx = if close == 0 {
					next += 1;
					next - 1
				} else {
					after[..close].parse().unwrap_or(usize::MAX)
				};
				if let Some(a) = args.get(idx) {
					out.push_str(a);
				}
				rest = &after[close + 1..];
			}
			_ => {
				out.push('{');
				rest = after;
			}
		}
	}
	out.push_str(rest);
	out
}

/// English → Turkish, sorted by the English text (byte order) for the binary search.
static TURKISH: &[(&str, &str)] = &[
	("+{} watching", "+{} izliyor"),
	("1 device", "1 cihaz"),
	("2 side by side", "Yan yana 2"),
	("2 stacked", "Üst üste 2"),
	("2\u{00d7}2 (four)", "2×2 (dört)"),
	("A device is connected.", "Bir cihaz bağlı."),
	("A fixed password for connecting to this PS5. Without one, a new one-time password is shown each time you host.", "Bu PS5’e bağlanmak için sabit bir parola. Yoksa her paylaşımda yeni bir tek seferlik parola gösterilir."),
	("A name, an ID or an address. Leave it empty to see all.", "Bir ad, ID ya da adres. Hepsini görmek için boş bırak."),
	("A new name for {}.", "{} için yeni bir ad."),
	("A new password shown on this PS5 for each connection. It can be turned off when a fixed password is set; it is not used with unattended access.", "Her bağlantı için bu PS5'te gösterilen yeni bir şifre. Sabit bir şifre ayarlıysa kapatılabilir; katılımsız erişimde kullanılmaz."),
	("A new version found while nothing streams is downloaded and installed without asking; the app then starts again.", "Yayın yokken bulunan yeni sürüm sormadan indirilip kurulur; ardından uygulama yeniden başlar."),
	("A part arrived damaged. Continue to copy it again.", "Bir parça bozuk geldi. Yeniden kopyalamak için devam et."),
	("A port from 1024 to 65535. Leave it empty for any free port.", "1024 ile 65535 arasında bir port. Boş bırakırsan boş bir port seçilir."),
	("A short pulse on the controller when you move through Pulsar\u{2019}s menus, choose something or go back.", "Pulsar menülerinde gezinirken, bir şey seçerken ya da geri dönerken kumandada kısa bir titreşim."),
	("A short rumble at the strength above.", "Yukarıdaki güçte kısa bir titreşim."),
	("A short sound when you move through Pulsar\u{2019}s menus, choose something or go back.", "Pulsar menülerinde gezinirken, bir şey seçerken ya da geri dönerken kısa bir ses."),
	("A stream or a connected device is cut off while it installs.", "Kurulum sırasında açık yayın veya bağlı cihaz kesilir."),
	("A stream smaller than its place on the TV is upscaled on the console's GPU with AMD FidelityFX Super Resolution 1 instead of stretched.", "TV'deki yerinden küçük bir yayın, gerilmek yerine konsolun GPU'sunda AMD FidelityFX Super Resolution 1 ile büyütülür."),
	("A word from a setting\u{2019}s name or its help. Leave it empty to see the tabs again.", "Bir ayarın adından ya da açıklamasından bir kelime. Sekmeleri yeniden görmek için boş bırak."),
	("About", "Hakkında"),
	("Access", "Erişim"),
	("Adaptive triggers", "Uyarlanabilir tetikler"),
	("Add to favourites", "Favorilere ekle"),
	("Address", "Adres"),
	("Allow", "İzin ver"),
	("Allow {}?", "{} bağlansın mı?"),
	("Also stop hosting: nobody can connect until Pulsar is opened again", "Paylaşımı da durdur: Pulsar yeniden açılana kadar kimse bağlanamaz"),
	("An IP address or a name, with its port when it is not the usual one: 192.168.1.20, 192.168.1.20:52310, pc.example.com:21118.", "Bir IP adresi ya da ad; port olağan değilse portuyla: 192.168.1.20, 192.168.1.20:52310, pc.example.com:21118."),
	("An update is available.", "Bir güncelleme var."),
	("Any", "Herhangi"),
	("Any (now {})", "Herhangi (şu an {})"),
	("Anyone with this ID can connect, without a password.", "Bu ID'yi bilen herkes şifresiz bağlanabilir."),
	("Applied when the menu closes", "Menü kapanınca uygulanır"),
	("Ask for HDR from hosts whose screen shows HDR. Needs an HDR TV and HDR turned on in the PS5\u{2019}s screen settings.", "Ekranı HDR gösteren cihazlardan HDR iste. HDR bir TV ve PS5’in ekran ayarlarında HDR’nin açık olması gerekir."),
	("Asks the host for 5.1 or 7.1 sound for this PS5\u{2019}s surround output. A host that cannot send it sends stereo. Surround sound is always compressed.", "Bu PS5’in çevresel ses çıkışı için ana bilgisayardan 5.1 veya 7.1 ses ister. Gönderemeyen bir ana bilgisayar stereo gönderir. Çevresel ses her zaman sıkıştırılmıştır."),
	("Asks the router (UPnP / NAT-PMP) to open this PS5\u{2019}s port, so devices outside this network can connect directly instead of through the relay.", "Routerdan (UPnP / NAT-PMP) bu PS5'in portunu açmasını ister; böylece bu ağın dışındaki cihazlar relay yerine doğrudan bağlanabilir."),
	("At start", "Açılışta"),
	("Audio", "Ses"),
	("Audio quality", "Ses kalitesi"),
	("Authorization", "Yetkilendirme"),
	("Authorization complete", "Yetkilendirme tamam"),
	("Auto", "Otomatik"),
	("Auto (console)", "Otomatik (konsol)"),
	("Auto ({})", "Otomatik ({})"),
	("Automatic", "Otomatik"),
	("Automatic adjustment", "Otomatik ayarlama"),
	("Automatic and Speed keep the delay lowest, for games. Quality gives a sharper picture with a little more delay, for working on a desktop.", "Otomatik ve Hız gecikmeyi en düşük tutar, oyunlar için. Kalite biraz daha gecikmeyle daha net görüntü verir, masaüstünde çalışmak için."),
	("Automatic connects directly when it can and through the relay otherwise. P2P only never uses the relay\u{2019}s traffic path; Relay only always does (it works behind any router, with a little more delay).", "Otomatik, mümkünse doğrudan, değilse relay üzerinden bağlanır. Yalnızca P2P trafiği hiçbir zaman relay'den geçirmez; Yalnızca relay her zaman geçirir (her routerın arkasında çalışır, biraz daha gecikmeyle)."),
	("Automatic: uncompressed sound when the host can send it, else the best compressed. Standard (128 kbit/s) and High (320 kbit/s) are compressed; Raw is uncompressed (about 1.5 Mbit/s).", "Otomatik: host gönderebiliyorsa sıkıştırılmamış ses, değilse en iyi sıkıştırılmış. Standart (128 kbit/s) ve Yüksek (320 kbit/s) sıkıştırılmıştır; Ham sıkıştırılmamıştır (yaklaşık 1,5 Mbit/s)."),
	("Average", "Ortalama"),
	("Back", "Geri"),
	("Best", "En iyi"),
	("Bitrate", "Bit hızı"),
	("Block its controls", "Kontrolünü engelle"),
	("Blue", "Mavi"),
	("Brightens an HDR stream on the TV. A computer desktop in HDR is shown at its SDR brightness and can look dim and pale; this raises it. The brightest parts may clip.", "HDR yayını TV'de parlaklaştırır. HDR'deki bir bilgisayar masaüstü SDR parlaklığında gösterilir ve sönük, soluk görünebilir; bu onu yükseltir. En parlak yerler kırpılabilir."),
	("Cancel", "İptal"),
	("Cancel the copy", "Kopyalamayı iptal et"),
	("Cancelled", "İptal edildi"),
	("Change", "Değiştir"),
	("Change password", "Şifreyi değiştir"),
	("Chat", "Sohbet"),
	("Check", "Doğrula"),
	("Check for updates", "Güncellemeleri denetle"),
	("Check now", "Şimdi denetle"),
	("Checked every 20 seconds: the time for one small message to the relay and back.", "20 saniyede bir ölçülür: küçük bir mesajın relay’e gidip gelme süresi."),
	("Checking", "Denetleniyor"),
	("Checking\u{2026}", "Denetleniyor…"),
	("Choose", "Seç"),
	("Choose a device", "Cihaz seç"),
	("Choose device", "Cihaz seç"),
	("Choose the device of screen 1 first.", "Önce 1. ekranın cihazını seç."),
	("Choose the device this part of the screen shows.", "Ekranın bu bölümünün göstereceği cihazı seç."),
	("Clear search", "Aramayı temizle"),
	("Close", "Kapat"),
	("Close Pulsar", "Pulsar'ı kapat"),
	("Close Pulsar?", "Pulsar kapatılsın mı?"),
	("Close menu", "Menüyü kapat"),
	("Code", "Kod"),
	("Component", "Bileşen"),
	("Connect", "Bağlan"),
	("Connect at start", "Açılışta bağlan"),
	("Connect by address", "Adresle bağlan"),
	("Connect to a device with its 9-digit ID", "9 haneli ID’siyle bir cihaza bağlan"),
	("Connected", "Bağlı"),
	("Connected to this PS5", "Bu PS5'e bağlı"),
	("Connected via relay", "Relay üzerinden bağlandı"),
	("Connecting", "Bağlanıyor"),
	("Connecting screen {}\u{2026}", "Ekran {} bağlanıyor…"),
	("Connecting to the relay\u{2026}", "Relay’e bağlanıyor…"),
	("Connecting\u{2026}", "Bağlanıyor…"),
	("Connection", "Bağlantı"),
	("Connection lost.", "Bağlantı koptu."),
	("Connection lost. It goes on when the devices are connected again.", "Bağlantı koptu. Cihazlar yeniden bağlanınca devam eder."),
	("Connection method", "Bağlantı yöntemi"),
	("Console", "Konsol"),
	("Continue", "Devam et"),
	("Controller", "Kumanda"),
	("Controller on the host", "Host'taki kumanda"),
	("Controller {}", "Kumanda {}"),
	("Controls blocked", "Kontrol engelli"),
	("Controls blocked until you give them back.", "Sen geri verene kadar kontrol engelli."),
	("Controls blocked. It removed the pairing itself.", "Kontrol engelli. Eşleşmeyi kendisi kaldırdı."),
	("Could not connect", "Bağlanamadı"),
	("Couldn\u{2019}t connect", "Bağlanılamadı"),
	("Cross on a device forgets it.", "Cross’a basınca seçili cihaz unutulur."),
	("Cross on a device forgets it. {} more are not listed.", "Cross’a basınca seçili cihaz unutulur. {} cihaz daha listede yok."),
	("Cross: forget a device or unblock it.", "Cross: cihazı unut ya da engeli kaldır."),
	("Cross: unpair", "Cross: eşleşmeyi kaldır"),
	("Cyan", "Turkuaz"),
	("Daily", "Günlük"),
	("Decode", "Çözme"),
	("Delete", "Sil"),
	("Deny", "Reddet"),
	("Desktop", "Masaüstü"),
	("Detailed stats", "Ayrıntılı istatistik"),
	("Details", "Ayrıntılar"),
	("Devices connect with the password alone again.", "Cihazlar yine yalnızca parolayla bağlanır."),
	("Devices that paired with this PS5 connect without a password and without approval. A device pairs from its own Pulsar, after it connected once with the password. Cross lists them, to forget one or all.", "Bu PS5 ile eşleşen cihazlar parolasız ve onaysız bağlanır. Bir cihaz, parolayla bir kez bağlandıktan sonra kendi Pulsar’ından eşleşir. Cross listeyi açar; birini ya da hepsini unutabilirsin."),
	("Devices type this to connect. Leave it empty to remove the password.", "Cihazlar bağlanmak için bunu yazar. Parolayı kaldırmak için boş bırak."),
	("Devices you connect to are kept here. Pulsar devices on your network show up on their own.", "Bağlandığın cihazlar burada durur. Ağındaki Pulsar cihazları kendiliğinden görünür."),
	("Direct", "Doğrudan"),
	("Disconnect", "Bağlantıyı kes"),
	("Disconnect this screen", "Bu ekranın bağlantısını kes"),
	("Disconnecting\u{2026}", "Bağlantı kesiliyor…"),
	("Done", "Tamam"),
	("Download", "İndir"),
	("Download: {}", "İndirme: {}"),
	("Downloads for every platform, documentation and the source code.", "Her platform için indirmeler, belgeler ve kaynak kod."),
	("DualShock 4", "DualShock 4"),
	("Each device in its own part of the screen, played with its own controller (the other players sign in on this PS5 with their controllers).", "Her cihaz ekranın kendi bölümünde, kendi kumandasıyla oynanır (diğer oyuncular kumandalarıyla bu PS5'te oturum açar)."),
	("Each pane is an independent game-stream session \u{2014} to the same or different hosts.", "Her bölme bağımsız bir oyun yayını oturumudur — aynı ya da farklı hostlara."),
	("Each player: L1 / R1 on your controller moves it to another screen.", "Her oyuncu: kumandandaki L1 / R1 onu başka ekrana taşır."),
	("Edit", "Düzenle"),
	("Edit look", "Görünümü düzenle"),
	("Ended", "Bitti"),
	("Ends the session", "Oturumu bitirir"),
	("Enter ID", "ID gir"),
	("Enter all {} digits first.", "Önce {} hanenin hepsini gir."),
	("Enter an ID or address", "ID ya da adres gir"),
	("Enter code", "Kodu gir"),
	("Enter password", "Parolayı gir"),
	("Enter the {}-digit code for {}.", "{1} için {0} haneli kodu gir."),
	("Enter this ID on the other device.", "Bu ID’yi diğer cihaza gir."),
	("Error", "Hata"),
	("Every 6 hours", "6 saatte bir"),
	("Every device that connects must also enter the code of an authenticator app on your phone, paired devices too. A device you allow on this PS5 is not asked.", "Bağlanan her cihaz, eşleşmiş olanlar da, telefonundaki doğrulama uygulamasının kodunu da girmeli. Bu PS5’te izin verdiğin bir cihaza sorulmaz."),
	("Exit", "Çıkış"),
	("Failed", "Başarısız"),
	("Files", "Dosyalar"),
	("Files that are complete stay. The rest is not copied.", "Tamamlanan dosyalar kalır. Kalanı kopyalanmaz."),
	("Fill", "Doldur"),
	("Find my controller", "Kumandamı bul"),
	("Finished", "Bitti"),
	("Fit", "Sığdır"),
	("For a host screen of another shape than the TV: Fit shows it whole with black bars, Stretch fills the TV, Fill cuts off what does not fit.", "Host ekranı TV'den farklı orandaysa: Sığdır tamamını siyah şeritlerle gösterir, Uzat TV'yi doldurur, Doldur sığmayan kısmı keser."),
	("Forget", "Unut"),
	("Forget all", "Hepsini unut"),
	("Forget all {} paired devices?", "Eşleşmiş {} cihazın hepsi unutulsun mu?"),
	("Forget the paired device?", "Eşleşmiş cihaz unutulsun mu?"),
	("Forget {}?", "{} unutulsun mu?"),
	("Frame pacing", "Kare düzenleme"),
	("Frame rate", "Kare hızı"),
	("Free, open-source remote desktop and game streaming.", "Ücretsiz, açık kaynak uzak masaüstü ve oyun yayını."),
	("From {}", "{} cihazından"),
	("From {} to {}", "{} cihazından {} klasörüne"),
	("Games", "Oyunlar"),
	("General", "Genel"),
	("Getting an ID\u{2026}", "ID alınıyor…"),
	("Give the controls back", "Kontrolü geri ver"),
	("Goes to the host\u{2019}s clipboard, ready to paste.", "Host'un panosuna gider, yapıştırmaya hazır."),
	("Green", "Yeşil"),
	("HD haptics", "HD titreşim"),
	("HDR brightness", "HDR parlaklığı"),
	("Hide", "Gizle"),
	("High", "Yüksek"),
	("Highest bitrate sent", "En yüksek gönderim bitrate'i"),
	("Host", "Host"),
	("Host this PS5", "Bu PS5’i paylaş"),
	("Hosting", "Paylaşım"),
	("Hosting could not start.", "Paylaşım başlatılamadı."),
	("Hosting password", "Paylaşım parolası"),
	("How far the pointer moves for the USB mouse and the touchpad.", "USB fare ve touchpad için imlecin ne kadar ilerlediği."),
	("How many pictures per second are asked for. 90 and 120 need a 120 Hz TV and a fast network; 90 is smoothest with Frame pacing on Paced + VRR.", "Saniyede kaç kare istenir. 90 ve 120 için 120 Hz bir TV ve hızlı bir ağ gerekir; 90, Kare düzenleme Düzenli + VRR iken en akıcıdır."),
	("How much FSR sharpens the upscaled picture.", "FSR'nin büyütülen görüntüyü ne kadar keskinleştireceği."),
	("How often Pulsar looks for a new version of itself on GitHub. Off: only when you choose Check now.", "Pulsar’ın GitHub’da yeni sürümüne ne sıklıkla baktığı. Kapalı: yalnızca Şimdi denetle seçilince."),
	("How should the screen split?", "Ekran nasıl bölünsün?"),
	("How strong the menu pulses feel on the controller.", "Menü titreşimlerinin kumandada ne kadar güçlü hissedileceği."),
	("How strongly the host\u{2019}s rumble shakes this controller.", "Host'tan gelen titreşimin bu kumandayı ne kadar güçlü salladığı."),
	("IP address or name", "IP adresi ya da ad"),
	("If it is connected now, its session ends. It needs the password again the next time it connects to this PS5.", "Şu an bağlıysa oturumu sonlanır. Bu PS5’e bir dahaki bağlanışında yine parola gerekir."),
	("Install", "Kur"),
	("Install automatically", "Otomatik yükle"),
	("It is removed from this PS5. You can add it again with its ID.", "Bu PS5’ten kaldırılır. ID’siyle yeniden ekleyebilirsin."),
	("It will connect to this PS5 without a password and without asking. You can forget it in Settings \u{203a} Hosting.", "Bu PS5’e parolasız ve sormadan bağlanacak. Ayarlar › Paylaşım’dan unutabilirsin."),
	("Keep", "Kalsın"),
	("Keep copying", "Kopyalamaya devam et"),
	("Keep holding for the menu", "Menü için basılı tut"),
	("Keep hosting", "Devam et"),
	("L1 / R1 move your controller to another screen, Triangle finds it.", "L1 / R1 kumandanı başka ekrana taşır, Üçgen onu bulur."),
	("Language", "Dil"),
	("Laptop", "Dizüstü"),
	("Latency", "Gecikme"),
	("Later", "Sonra"),
	("Leave split screen", "Bölünmüş ekrandan çık"),
	("Leave: Menu \u{203a} Disconnect", "Çıkış: Menü › Bağlantıyı kes"),
	("Left out: {}", "Atlanan: {}"),
	("Let devices connect without a password and without approval on this PS5. Turn it on only if you trust everyone who knows the ID.", "Cihazlar bu PS5’e parolasız ve onaysız bağlansın. Yalnızca ID’yi bilen herkese güveniyorsan aç."),
	("Letter", "Harf"),
	("Letters", "Harfler"),
	("Licence", "Lisans"),
	("Light", "Hafif"),
	("Link measured \u{00b7} {} Mbit/s", "Bağlantı ölçüldü · {} Mbit/s"),
	("Link measured \u{00b7} {}+ Mbit/s", "Bağlantı ölçüldü · {}+ Mbit/s"),
	("Local port", "Yerel port"),
	("Log file", "Günlük dosyası"),
	("Look for a new version now.", "Yeni sürüme şimdi bak."),
	("Lower case", "Küçük harf"),
	("Lower the resolution on a weak link", "Zayıf bağlantıda çözünürlüğü düşür"),
	("Main", "Ana"),
	("Make a new copy", "Yeni kopya oluştur"),
	("Manage", "Yönet"),
	("Measure the link first", "Önce bağlantıyı ölç"),
	("Measures the link for about a second before the stream starts, so it begins at a bitrate the link can carry.", "Yayın başlamadan önce bağlantıyı yaklaşık bir saniye ölçer; böylece bağlantının taşıyabileceği bir bitrate ile başlar."),
	("Medium", "Orta"),
	("Menu", "Menü"),
	("Menu sounds", "Menü sesleri"),
	("Menu vibration", "Menü titreşimi"),
	("Menu: hold Options, or press L1 + R1 + Options", "Menü: Options'a basılı tut ya da L1 + R1 + Options'a bas"),
	("Message", "Mesaj"),
	("Microphone", "Mikrofon"),
	("Monitor", "Monitör"),
	("More bitrate gives a cleaner picture and needs a faster network. Auto adapts to the connection while you play.", "Daha yüksek bit hızı daha temiz görüntü verir ve daha hızlı bir ağ ister. Otomatik, oynarken bağlantıya uyar."),
	("Mouse speed", "Fare hızı"),
	("Move my controller", "Kumandamı taşı"),
	("Name", "Ad"),
	("Name of this PS5", "Bu PS5’in adı"),
	("Nearby", "Ağda"),
	("Needed", "Gerekli"),
	("Network", "Ağ"),
	("New one-time password", "Yeni tek kullanımlık şifre"),
	("No answer", "Cevap yok"),
	("No controller", "Kumanda yok"),
	("No devices yet", "Henüz cihaz yok"),
	("No password next time", "Bir dahaki sefere şifresiz"),
	("No setting has these words.", "Bu kelimeleri içeren ayar yok."),
	("Nobody is connected.", "Bağlı kimse yok."),
	("None", "Yok"),
	("None listed", "Listelenmiyor"),
	("Normal", "Normal"),
	("Not enough free space on the other device.", "Diğer cihazda yeterli boş alan yok."),
	("Not enough free space on this PS5. Make room, then continue.", "Bu PS5’te yeterli boş alan yok. Yer aç, sonra devam et."),
	("Not needed", "Gerekmiyor"),
	("Not set", "Ayarlanmadı"),
	("Not signed in", "Giriş yapılmadı"),
	("Not used while unattended access is on: nobody is asked for a password.", "Gözetimsiz erişim açıkken kullanılmaz: kimseye parola sorulmaz."),
	("Nothing can be saved in that folder of the other device.", "Diğer cihazın o klasörüne kayıt yapılamıyor."),
	("Nothing can be saved in this folder of the PS5.", "PS5'in bu klasörüne kayıt yapılamıyor."),
	("Nothing is being copied.", "Kopyalanan bir şey yok."),
	("Off", "Kapalı"),
	("Off now", "Şu an kapalı"),
	("Off: devices get the picture only. Applies to the next session.", "Kapalı: cihazlar yalnızca görüntüyü alır. Sonraki oturumda geçerli olur."),
	("Offline", "Çevrimdışı"),
	("On", "Açık"),
	("On a weak link the resolution and the frame rate step down too, so the picture stays smooth.", "Zayıf bağlantıda çözünürlük ve kare hızı da düşer; görüntü akıcı kalır."),
	("On now", "Şu an açık"),
	("On this network", "Bu ağda"),
	("One above the other", "Alt alta"),
	("One finger moves the host\u{2019}s pointer, a press clicks, two fingers scroll. Off: the touchpad goes to the host\u{2019}s DualSense.", "Tek parmak host'un imlecini hareket ettirir, basmak tıklar, iki parmak kaydırır. Kapalıysa touchpad host'un DualSense'ine gider."),
	("One-time password", "Tek kullanımlık şifre"),
	("Online", "Çevrimiçi"),
	("Only for a relay that asks for a password (and perhaps a two-factor code); Pulsar\u{2019}s own does not. You sign in once: the relay gives this PS5 a key that is kept instead of the password.", "Yalnızca parola (ve belki doğrulama kodu) isteyen bir relay için; Pulsar’ın kendi relay’i istemez. Bir kez giriş yaparsın: relay bu PS5’e, parola yerine saklanan bir anahtar verir."),
	("Only watch", "Sadece izle"),
	("Only watch when I connect", "Bağlanınca sadece izle"),
	("Open", "Aç"),
	("Open a port on the router", "Routerda port aç"),
	("Open source licences", "Açık kaynak lisansları"),
	("Options", "Seçenekler"),
	("Orange", "Turuncu"),
	("Other devices see this PS5 by this name. Leave it empty to use your profile\u{2019}s name.", "Diğer cihazlar bu PS5’i bu adla görür. Profil adını kullanmak için boş bırak."),
	("P2P established", "P2P kuruldu"),
	("P2P only", "Yalnızca P2P"),
	("PC", "PC"),
	("Paced", "Düzenli"),
	("Paced + VRR", "Düzenli + VRR"),
	("Paced shows the pictures one per refresh, in the order they came: less judder on an uneven link, one frame more delay. Paced + VRR also lets a VRR TV follow the stream\u{2019}s own frame rate (VRR on in the PS5\u{2019}s screen settings). Off shows the newest picture at once.", "Düzenli, kareleri geldikleri sırayla, her yenilemede bir tane gösterir: düzensiz bağlantıda daha az takılma, bir kare daha fazla gecikme. Düzenli + VRR ayrıca VRR destekli bir TV’nin yayının kendi kare hızını izlemesini sağlar (PS5’in ekran ayarlarında VRR açık olmalı). Kapalı, en yeni kareyi hemen gösterir."),
	("Packet loss", "Paket kaybı"),
	("Pair", "Eşleştir"),
	("Pair this PS5", "Bu PS5’i eşleştir"),
	("Pair with {}?", "{} ile eşleşilsin mi?"),
	("Paired", "Eşleşti"),
	("Paired devices", "Eşleşmiş cihazlar"),
	("Pairing\u{2026}", "Eşleştiriliyor…"),
	("Parts were lost on the way. Send it again.", "Bazı parçalar yolda kayboldu. Yeniden gönder."),
	("Password", "Parola"),
	("Password needed", "Şifre gerekli"),
	("Password needed: Cross, or allow it there", "Şifre gerekli: Çarpı ya da orada izin ver"),
	("Pause", "Duraklat"),
	("Paused", "Duraklatıldı"),
	("Phone", "Telefon"),
	("Picture", "Görüntü"),
	("Picture fit", "Görüntü sığdırma"),
	("Picture, sound, monitor", "Görüntü, ses, monitör"),
	("Play", "Oyna"),
	("Play the sound of the other device on this PS5.", "Diğer cihazın sesini bu PS5’te çal."),
	("Play this PS5 from your other devices.", "Bu PS5’i diğer cihazlarından oyna."),
	("Port", "Port"),
	("Preparing the stream\u{2026}", "Yayın hazırlanıyor…"),
	("Pulsar device", "Pulsar cihazı"),
	("Pulsar for PlayStation 5.", "PlayStation 5 için Pulsar."),
	("Pulsar is built with these {} components. Thank you to their authors.", "Pulsar bu {} bileşenle yapıldı. Yazarlarına teşekkürler."),
	("Pulsar is free software under the GNU General Public License, version 3 or later.", "Pulsar, GNU Genel Kamu Lisansı sürüm 3 veya sonrası altında özgür yazılımdır."),
	("Quality", "Kalite"),
	("Raw", "Ham"),
	("Ready", "Hazır"),
	("Received {}", "Alındı: {}"),
	("Received {} files, last: {}", "{} dosya alındı, sonuncusu: {}"),
	("Receiving {}", "Alınıyor: {}"),
	("Reconnect", "Yeniden bağlan"),
	("Red", "Kırmızı"),
	("Registering", "Kaydoluyor"),
	("Relay", "Relay"),
	("Relay offline", "Relay kapalı"),
	("Relay only", "Yalnızca relay"),
	("Relay password", "Relay parolası"),
	("Relay sign-in", "Relay girişi"),
	("Relay two-factor code", "Relay doğrulama kodu"),
	("Remote device", "Uzak cihaz"),
	("Remove from favourites", "Favorilerden çıkar"),
	("Remove from the list", "Listeden kaldır"),
	("Rename", "Yeniden adlandır"),
	("Resolution", "Çözünürlük"),
	("Run a relay on this PS5", "Bu PS5'te relay çalıştır"),
	("Runs a Pulsar relay on this PS5 for the devices on this network: they type the address shown here as their relay and need no internet to find each other. This PS5 then hosts on it.", "Bu ağdaki cihazlar için bu PS5'te bir Pulsar relay çalıştırır: burada gösterilen adresi relay olarak yazarlar ve birbirlerini bulmak için internete ihtiyaç duymazlar. Bu PS5 de o relay üzerinden paylaşım yapar."),
	("Save", "Kaydet"),
	("Save a password", "Şifre kaydet"),
	("Save this host", "Bu cihazı kaydet"),
	("Save {}?", "{} kaydedilsin mi?"),
	("Saved", "Kayıtlı"),
	("Saved devices stay on the home screen, also when they are not on this network.", "Kayıtlı cihazlar bu ağda olmasalar da ana ekranda kalır."),
	("Scan the code with an authenticator app (Google Authenticator, Microsoft Authenticator, 1Password, \u{2026}), or type this key into it:", "Kodu bir doğrulama uygulamasıyla tara (Google Authenticator, Microsoft Authenticator, 1Password, …) ya da bu anahtarı uygulamaya yaz:"),
	("Screen adaptation", "Ekran uyarlama"),
	("Screen {}", "Ekran {}"),
	("Screen {} of {}", "Ekran {} / {}"),
	("Scroll", "Kaydır"),
	("Search", "Ara"),
	("Search settings", "Ayarlarda ara"),
	("Search: {}", "Arama: {}"),
	("Second screen", "İkinci ekran"),
	("Select", "Seç"),
	("Send a message", "Mesaj gönder"),
	("Send text", "Metin gönder"),
	("Send this PS5\u{2019}s sound", "Bu PS5'in sesini gönder"),
	("Sending {}", "Gönderiliyor: {}"),
	("Sent to the connected device.", "Bağlı cihaza gönderilir."),
	("Sent to the person at the host.", "Host'taki kişiye gönderilir."),
	("Sent when connecting, so the host does not ask. Leave it empty to forget it.", "Bağlanırken gönderilir, host sormaz. Unutmak için boş bırak."),
	("Sent {}", "Gönderildi: {}"),
	("Session", "Oturum"),
	("Session ended", "Oturum sona erdi"),
	("Session length: {}", "Oturum süresi: {}"),
	("Set", "Ayarlı"),
	("Set up", "Kur"),
	("Settings", "Ayarlar"),
	("Sharpening", "Keskinleştirme"),
	("Shift", "Büyük harf"),
	("Show", "Göster"),
	("Show resolution, frame rate, bitrate and ping in a small strip at the top of the stream.", "Çözünürlüğü, kare hızını, bit hızını ve pingi yayının üstünde küçük bir şeritte göster."),
	("Side by side", "Yan yana"),
	("Sign in", "Giriş yap"),
	("Sign in to the relay", "Relay’e giriş yap"),
	("Signed in", "Giriş yapıldı"),
	("Someone at the other device has to allow this connection.", "Diğer cihazın başındaki biri bu bağlantıya izin vermeli."),
	("Someone is guessing two-factor codes", "Biri doğrulama kodlarını tahmin etmeye çalışıyor"),
	("Someone who connects can only watch until you allow control: Options on the hosting card, then Give the controls back.", "Bağlanan kişi, sen kontrol izni verene kadar sadece izler: paylaşım kartında Options, sonra Kontrolü geri ver."),
	("Something went wrong with the copy.", "Kopyalamada bir sorun oldu."),
	("Speed", "Hız"),
	("Split screen", "Bölünmüş ekran"),
	("Standard", "Standart"),
	("Start again", "Yeniden başlat"),
	("Start hosting", "Paylaşımı başlat"),
	("Start hosting whenever Pulsar opens, so this PS5 can always be reached.", "Pulsar her açıldığında paylaşımı başlat; böylece bu PS5’e her zaman ulaşılır."),
	("Start new connections without control", "Yeni bağlantılar kontrolsüz başlasın"),
	("Start with the app", "Uygulamayla başlat"),
	("Starting", "Başlıyor"),
	("Starting the new version\u{2026}", "Yeni sürüm başlatılıyor…"),
	("Starting\u{2026}", "Başlatılıyor…"),
	("Starts the game on the host and streams it.", "Oyunu host'ta başlatır ve yayınlar."),
	("Stats", "İstatistikler"),
	("Stats while streaming", "Yayında istatistikler"),
	("Stay", "Vazgeç"),
	("Stop", "Durdur"),
	("Stop copying {}?", "{} kopyalanmasın mı?"),
	("Stop hosting", "Paylaşımı durdur"),
	("Stop hosting?", "Paylaşım durdurulsun mu?"),
	("Stopped: the device has no control of this PS5.", "Durdu: cihazın bu PS5’te kontrolü yok."),
	("Stopped: the host has not given this PS5 control.", "Durdu: host bu PS5’e kontrol vermedi."),
	("Stream", "Yayın"),
	("Stream quality, hosting, network", "Yayın kalitesi, paylaşım, ağ"),
	("Streaming", "Yayında"),
	("Stretch", "Uzat"),
	("Strong", "Güçlü"),
	("Submit", "Gönder"),
	("Surround sound", "Çevresel ses"),
	("Switch", "Aç/kapat"),
	("Switch tab", "Sekme değiştir"),
	("Symbols", "Simgeler"),
	("TV", "TV"),
	("Test", "Dene"),
	("Test vibration", "Titreşimi dene"),
	("Text", "Metin"),
	("That code was not accepted. Try again.", "Bu kod kabul edilmedi. Tekrar dene."),
	("That is not an address. Example: relay.example.com:21116", "Bu bir adres değil. Örnek: relay.example.com:21116"),
	("That is not an address. Type an IP like 192.168.1.20, or with its port: 192.168.1.20:52310.", "Bu bir adres değil. 192.168.1.20 gibi bir IP yaz ya da portuyla: 192.168.1.20:52310."),
	("That is not an address. Type an IP or a name, with its port when needed: 192.168.1.20:52310, pc.example.com.", "Bu bir adres değil. Bir IP ya da ad yaz, gerekirse portuyla: 192.168.1.20:52310, pc.example.com."),
	("That password was not accepted. Try again, or allow it on the other device.", "Bu şifre kabul edilmedi. Tekrar dene ya da diğer cihazda izin ver."),
	("The 6-digit code your authenticator app shows for Pulsar.", "Doğrulama uygulamanın Pulsar için gösterdiği 6 haneli kod."),
	("The 6-digit code, if the relay asks for one. Leave it empty if it does not.", "Relay istiyorsa 6 haneli kod. İstemiyorsa boş bırak."),
	("The ID or the address of the device for the second player. Their controller plays it.", "İkinci oyuncunun cihazının ID'si ya da adresi. Onu kendi kumandasıyla oynar."),
	("The ID or the address of the device for this part of the screen.", "Ekranın bu bölümü için cihazın ID'si ya da adresi."),
	("The IP address of a device on this network or a reachable one, like 192.168.1.20 or 192.168.1.20:52310.", "Bu ağdaki ya da erişilebilen bir cihazın IP adresi; örneğin 192.168.1.20 veya 192.168.1.20:52310."),
	("The UDP port this PS5 hosts on. Empty: a free one each time. Set one to forward it on your router by hand.", "Bu PS5'in paylaşım yaptığı UDP portu. Boş: her seferinde boş bir port. Routerda elle yönlendirmek için bir port belirle."),
	("The address of a Pulsar relay, like relay.example.com:21116. Leave it empty for Pulsar\u{2019}s own.", "Bir Pulsar relay’inin adresi, örneğin relay.example.com:21116. Pulsar’ınki için boş bırak."),
	("The bitrate follows the link: it goes down when packets are lost and back up when the link allows. Off: it stays where it started.", "Bitrate bağlantıyı izler: paket kaybolunca düşer, bağlantı izin verince yeniden yükselir. Kapalı: başladığı yerde kalır."),
	("The colour of its card", "Kartının rengi"),
	("The connection was closed.", "Bağlantı kapandı."),
	("The device this part of the screen shows.", "Ekranın bu bölümünün gösterdiği cihaz."),
	("The drive is not connected to the other device. Connect it again, then continue.", "Sürücü diğer cihaza bağlı değil. Yeniden takıp devam et."),
	("The drive is not connected. Connect it again, then continue.", "Sürücü bağlı değil. Yeniden takıp devam et."),
	("The drive is not connected. Connect it, then continue on the other device.", "Sürücü bağlı değil. Takıp diğer cihazda devam et."),
	("The files are not there any more.", "Dosyalar artık yerinde yok."),
	("The files cannot be reached any more. Choose them again.", "Dosyalara artık ulaşılamıyor. Onları yeniden seç."),
	("The files were not accepted.", "Dosyalar kabul edilmedi."),
	("The fine vibrations of games made for the DualSense, from a host with a virtual DualSense.", "DualSense için yapılmış oyunların ince titreşimleri; sanal DualSense olan bir host'tan."),
	("The folder is already on the other device. Choose what to do.", "Klasör diğer cihazda zaten var. Ne yapılacağını seç."),
	("The folder is already on this PS5. Choose what to do.", "Klasör bu PS5'te zaten var. Ne yapılacağını seç."),
	("The folder is already there. The other device is asked what to do.", "Klasör zaten var. Ne yapılacağı diğer cihazda soruluyor."),
	("The folder is gone. Put it back, then continue.", "Klasör artık yok. Geri koyup devam et."),
	("The folder is not there on the other device.", "Klasör diğer cihazda yok."),
	("The host switches its monitor to this screen\u{2019}s size for the session and back afterwards, so the picture fills the TV without black bars (Windows hosts).", "Host, oturum boyunca monitörünü bu ekranın boyutuna geçirir, sonra geri alır; görüntü siyah bant olmadan TV'yi doldurur (Windows host'lar)."),
	("The language of Pulsar on this PS5. Auto follows the language of the console.", "Pulsar’ın bu PS5’teki dili. Otomatik, konsolun dilini izler."),
	("The libraries, fonts and code Pulsar is built with: their versions and licences. Cross lists them.", "Pulsar'ın kullandığı kütüphaneler, fontlar ve kodlar: sürümleri ve lisansları. Cross ile listelenir."),
	("The link is losing packets. A cable or a closer Wi-Fi access point helps.", "Bağlantı paket kaybediyor. Kablo ya da daha yakın bir Wi-Fi erişim noktası yardımcı olur."),
	("The most this PS5 sends to a connected device. Automatic follows the link; a lower figure leaves room on a slow upload. Applies to the next session.", "Bu PS5'in bağlı bir cihaza gönderdiği en fazla. Otomatik bağlantıyı izler; daha düşük bir değer yavaş yüklemede yer bırakır. Sonraki oturumda geçerli olur."),
	("The name other devices see for this PS5. Cross changes it; empty uses your profile\u{2019}s name.", "Diğer cihazların bu PS5 için gördüğü ad. Çarpı ile değiştirilir; boş bırakılırsa profil adın kullanılır."),
	("The other device asks for its password. Someone there can allow it instead.", "Diğer cihaz şifresini istiyor. Oradaki biri bunun yerine izin verebilir."),
	("The other device cannot reach the files any more.", "Diğer cihaz dosyalara artık ulaşamıyor."),
	("The other device could not save the files.", "Diğer cihaz dosyaları kaydedemedi."),
	("The other device did not answer.", "Diğer cihaz yanıt vermedi."),
	("The other device needs a newer Pulsar for this.", "Bunun için diğer cihaza daha yeni bir Pulsar gerekiyor."),
	("The password of {}.", "{} parolası."),
	("The picture on its card", "Kartındaki resim"),
	("The picture size asked from the host. Auto follows the host\u{2019}s screen.", "Karşı cihazdan istenen görüntü boyutu. Otomatik, karşı cihazın ekranına uyar."),
	("The picture size asked from the host. Auto follows the host\u{2019}s screen. With 1440p and 4K, Pulsar draws in 4K (the console scales it to your TV).", "Host'tan istenen görüntü boyutu. Otomatik, host'un ekranını izler. 1440p ve 4K'da Pulsar 4K çizer (konsol bunu TV'ne uyarlar)."),
	("The relay has too many devices from this network. Close Pulsar on one of them, or try again later.", "Relay’de bu ağdan çok fazla cihaz var. Birinde Pulsar’ı kapat ya da sonra yeniden dene."),
	("The relay lets devices reach this PS5 from anywhere, not only on this network: they find each other through it and connect directly when they can. Sessions are encrypted end to end. The figure in front is its round trip. Type the address of your own relay to use it; an empty address goes back to Pulsar\u{2019}s. Hosting starts again on the new relay, with the ID that relay gives this PS5.", "Relay, cihazların bu PS5’e yalnızca bu ağdan değil her yerden ulaşmasını sağlar: cihazlar birbirini onun üzerinden bulur ve mümkünse doğrudan bağlanır. Oturumlar uçtan uca şifrelidir. Öndeki sayı gidip gelme süresidir. Kendi relay’ini kullanmak için adresini yaz; boş adres Pulsar’ınkine döner. Paylaşım yeni relay’de, o relay’in bu PS5’e verdiği ID ile yeniden başlar."),
	("The relay\u{2019}s data limit for copies is used up. Connect again, then continue.", "Relay’in kopyalar için veri sınırı doldu. Yeniden bağlanıp devam et."),
	("The resistance a game puts on L2 and R2, from a host with a virtual DualSense.", "Oyunun L2 ve R2'ye verdiği direnç; sanal DualSense olan bir host'tan."),
	("The server that helps devices find each other. Sessions are encrypted end to end. Type the address of your own relay to use it; an empty address goes back to Pulsar\u{2019}s. Hosting starts again on the new relay, with the ID that relay gives this PS5.", "Cihazların birbirini bulmasına yardım eden sunucu. Oturumlar uçtan uca şifrelidir. Kendi relay’ini kullanmak için adresini yaz; boş adres Pulsar’ınkine döner. Paylaşım yeni relay’de, o relay’in bu PS5’e verdiği ID ile yeniden başlar."),
	("The sessions of those connected now end. They need the password again the next time they connect to this PS5.", "Şu an bağlı olanların oturumu sonlanır. Bu PS5’e bir dahaki bağlanışlarında yine parola gerekir."),
	("The update did not go through.", "Güncelleme tamamlanamadı."),
	("The video format the host sends. HEVC looks sharper at the same bitrate, H.264 works with every host. Auto picks the best one both sides support.", "Karşı cihazın gönderdiği görüntü biçimi. HEVC aynı bit hızında daha net görünür, H.264 her cihazla çalışır. Otomatik, iki tarafın da desteklediği en iyisini seçer."),
	("Then enter the 6-digit code it shows. Every device that connects will be asked for the code of the moment.", "Sonra uygulamanın gösterdiği 6 haneli kodu gir. Bağlanan her cihazdan o anki kod istenir."),
	("This PS5", "Bu PS5"),
	("This PS5 could not save the files.", "Bu PS5 dosyaları kaydedemedi."),
	("This PS5 has no such folder.", "Bu PS5'te böyle bir klasör yok."),
	("This device wants to see and control this PS5. View only lets it watch without control.", "Bu cihaz bu PS5’i görmek ve kontrol etmek istiyor. Sadece izle ile kontrol etmeden izler."),
	("This host does not offer HDR", "Bu host HDR sunmuyor"),
	("This host lists no games.", "Bu host oyun listelemiyor."),
	("To the host\u{2019}s clipboard", "Host'un panosuna"),
	("To {}", "{} cihazına"),
	("Too many copies at once. Try again later.", "Aynı anda çok fazla kopya var. Sonra yeniden dene."),
	("Too many failed relay sign-ins from this network. Try again in a few minutes.", "Bu ağdan çok fazla başarısız relay girişi yapıldı. Birkaç dakika sonra yeniden dene."),
	("Tools", "Araçlar"),
	("Touchpad as mouse", "Touchpad fare olsun"),
	("Try again", "Tekrar dene"),
	("Turn down on a weak link", "Zayıf bağlantıda kıs"),
	("Turn off", "Kapat"),
	("Turn the two-factor code off?", "Doğrulama kodu kapatılsın mı?"),
	("Two by two", "2×2"),
	("Two to four devices on one screen, a controller each", "Tek ekranda iki ila dört cihaz, her birine bir kumanda"),
	("Two-factor code", "Doğrulama kodu"),
	("Type a name first.", "Önce bir ad yaz."),
	("Type the 9-digit ID shown on the other device.", "Diğer cihazda görünen 9 haneli ID’yi yaz."),
	("Type the password first.", "Önce parolayı yaz."),
	("Unattended", "Gözetimsiz"),
	("Unattended access", "Gözetimsiz erişim"),
	("Unknown", "Bilinmiyor"),
	("Up to date", "Güncel"),
	("Update", "Güncelle"),
	("Update now", "Şimdi güncelle"),
	("Update the folder", "Klasörü güncelle"),
	("Update {}", "Güncelleme {}"),
	("Updates", "Güncellemeler"),
	("Updating replaces files on the other device that differ, also ones that are newer there (for example game saves). It deletes nothing.", "Güncelleme, diğer cihazda farklı olan dosyaların yerine yenilerini koyar; orada daha yeni olanlar da değişir (örneğin oyun kayıtları). Hiçbir şey silinmez."),
	("Updating replaces files on this PS5 that differ, also ones that are newer here (for example game saves). It deletes nothing.", "Güncelleme, bu PS5'te farklı olan dosyaların yerine yenilerini koyar; burada daha yeni olanlar da değişir (örneğin oyun kayıtları). Hiçbir şey silinmez."),
	("Updating\u{2026}", "Güncelleniyor…"),
	("Upscaling (FSR 1)", "Ölçekleme (FSR 1)"),
	("Used {}", "{} kullanıldı"),
	("Version", "Sürüm"),
	("Vibration", "Titreşim"),
	("Vibration strength", "Titreşim gücü"),
	("Video", "Görüntü"),
	("View", "Görüntüle"),
	("View only", "Sadece izle"),
	("Violet", "Mor"),
	("Waiting for an ID from the relay\u{2026}", "Relay’den ID bekleniyor…"),
	("Waiting for approval\u{2026}", "Onay bekleniyor…"),
	("Waiting for its turn", "Sırasını bekliyor"),
	("Waiting for the password", "Şifre bekleniyor"),
	("Weak", "Zayıf"),
	("Website", "Web sitesi"),
	("Weekly", "Haftalık"),
	("What Pulsar on this PS5 writes down while it runs. Send it along when something goes wrong.", "Pulsar'ın bu PS5'te çalışırken kaydettikleri. Bir sorun olduğunda bunu da gönder."),
	("What is new", "Yenilikler"),
	("What the host sees this controller as. Automatic: a DualSense where the host has one (touchpad, motion, adaptive triggers, haptics), else a gamepad. Xbox or DualShock 4 for games that only know those.", "Host'un bu kumandayı ne olarak gördüğü. Otomatik: host'ta varsa DualSense (touchpad, hareket, uyarlanabilir tetikler, titreşim), yoksa gamepad. Yalnızca onları tanıyan oyunlar için Xbox veya DualShock 4."),
	("When Pulsar opens, it connects to this device at once.", "Pulsar açılınca hemen bu cihaza bağlanır."),
	("When Pulsar opens, it connects to this saved device at once (as a kiosk). Off: the home screen.", "Pulsar açılınca bu kayıtlı cihaza hemen bağlanır (kiosk gibi). Kapalı: ana ekran."),
	("While the link loses packets, haptics and triggers pause so the picture and sound keep the bandwidth.", "Bağlantı paket kaybettiği sürece titreşim ve tetikler durur; bant genişliği görüntü ve sese kalır."),
	("With a host that has no DualSense: one finger moves the pointer, a press clicks, two fingers scroll.", "DualSense'i olmayan bir host'ta: tek parmak imleci hareket ettirir, basmak tıklar, iki parmak kaydırır."),
	("Without a chosen folder, files are saved in {}.", "Klasör seçilmezse dosyalar şuraya kaydedilir: {}"),
	("Worst", "En kötü"),
	("Wrong password. Try again.", "Parola yanlış. Tekrar dene."),
	("Wrong password: Cross to try again", "Yanlış şifre: tekrar denemek için Çarpı"),
	("Xbox", "Xbox"),
	("You will go back to the PS5 home screen.", "PS5 ana ekranına dönersin."),
	("Your controller, keyboard and mouse don\u{2019}t reach the other device until you turn Only watch off in the stream menu\u{2019}s settings.", "Yayın menüsünün ayarlarında Sadece izle’yi kapatana kadar kumandan, klavyen ve faren karşı cihaza gitmez."),
	("decode", "çözme"),
	("encode", "kodlama"),
	("jitter", "jitter"),
	("just now", "az önce"),
	("no control", "kontrolsüz"),
	("now", "şimdi"),
	("repaired", "onarılan"),
	("view only", "sadece izliyor"),
	("{} % loss", "%{} kayıp"),
	("{} asks for a password and a two-factor code before this PS5 can use it.", "{} bu PS5’in kullanabilmesi için parola ve iki adımlı doğrulama kodu istiyor."),
	("{} asks for a password before this PS5 can use it.", "{} bu PS5’in kullanabilmesi için parola istiyor."),
	("{} asks for its password.", "{} parolasını istiyor."),
	("{} available", "{} mevcut"),
	("{} components", "{} bileşen"),
	("{} d ago", "{} gün önce"),
	("{} devices", "{} cihaz"),
	("{} did not take the password or the code. Sign in again to use it.", "{} parolayı ya da kodu kabul etmedi. Kullanmak için yeniden giriş yap."),
	("{} files", "{} dosya"),
	("{} games", "{} oyun"),
	("{} h ago", "{} sa önce"),
	("{} h {} min", "{} sa {} dk"),
	("{} is already there", "{} zaten var"),
	("{} is connected and will be disconnected.", "{} bağlı, bağlantısı kesilecek."),
	("{} left", "{} kaldı"),
	("{} min ago", "{} dk önce"),
	("{} min {} s", "{} dk {} sn"),
	("{} mo ago", "{} ay önce"),
	("{} of {}", "{} / {}"),
	("{} s", "{} sn"),
	("{} s ago", "{} sn önce"),
	("{} wk ago", "{} hf önce"),
	("{} wrong codes within a day. Nobody got in with them, and Pulsar limits how many can be tried.", "Bir gün içinde {} yanlış kod girildi. Bunlarla kimse giremedi; Pulsar kaç kod denenebileceğini de sınırlıyor."),
	("{} y ago", "{} yıl önce"),
	("{} \u{00b7} {} available", "{} · {} hazır"),
];

#[cfg(test)]
mod tests {
	use super::*;

	/// The value slots of a template, sorted: `{}` counts up from 0, `{N}` is N.
	fn slots(t: &str) -> Vec<usize> {
		let mut out = Vec::new();
		let mut next = 0;
		let mut rest = t;
		while let Some(open) = rest.find('{') {
			let after = &rest[open + 1..];
			match after.find('}') {
				Some(close) if after[..close].bytes().all(|b| b.is_ascii_digit()) => {
					out.push(if close == 0 {
						next += 1;
						next - 1
					} else {
						after[..close].parse().unwrap()
					});
					rest = &after[close + 1..];
				}
				_ => rest = after,
			}
		}
		out.sort_unstable();
		out
	}

	const TABLES: [(&str, &[(&str, &str)]); 3] =
		[("tr", TURKISH), ("ru", crate::i18n_ru::RUSSIAN), ("kk", crate::i18n_kk::KAZAKH)];

	#[test]
	fn table_is_sorted_and_unique() {
		for (name, table) in TABLES {
			for w in table.windows(2) {
				assert!(w[0].0 < w[1].0, "{name}: {:?} must come before {:?}", w[1].0, w[0].0);
			}
		}
	}

	#[test]
	fn placeholders_match() {
		for (name, table) in TABLES {
			for (en, tr) in table {
				assert_eq!(slots(en), slots(tr), "{name}: {en:?} -> {tr:?}");
				assert!(!tr.trim().is_empty(), "{name}: {en:?} has an empty translation");
			}
		}
	}

	/// Every language has every string Turkish has (Turkish is kept complete by the screens' tests).
	#[test]
	fn languages_are_complete() {
		for (name, table) in &TABLES[1..] {
			let missing: Vec<&str> =
				TURKISH.iter().map(|(en, _)| *en).filter(|en| table.binary_search_by(|(k, _)| (*k).cmp(en)).is_err()).collect();
			assert!(missing.is_empty(), "{name} lacks {} strings, first: {:?}", missing.len(), &missing[..missing.len().min(5)]);
			let extra: Vec<&str> =
				table.iter().map(|(en, _)| *en).filter(|en| TURKISH.binary_search_by(|(k, _)| (*k).cmp(en)).is_err()).collect();
			assert!(extra.is_empty(), "{name} has strings Turkish lacks: {:?}", &extra[..extra.len().min(5)]);
		}
	}

	#[test]
	fn lookup_and_fallback() {
		assert_eq!(tr(Language::English, "Settings"), "Settings");
		assert_eq!(tr(Language::Auto, "Settings"), "Settings");
		assert_eq!(tr(Language::Turkish, "Settings"), "Ayarlar");
		assert_eq!(tr(Language::Turkish, "Living Room PS5"), "Living Room PS5");
		assert_eq!(trf(Language::Turkish, "Forget {}?", &["Gaming PC"]), "Gaming PC unutulsun mu?");
		assert_eq!(
			trf(Language::Turkish, "Enter the {}-digit code for {}.", &["6", "Gaming PC"]),
			"Gaming PC için 6 haneli kodu gir."
		);
		assert_eq!(trf(Language::English, "Used {}", &["2 h ago"]), "Used 2 h ago");
		assert_eq!(fill("a {x} {} {9}", &["1"]), "a {x} 1 ");
	}

	#[test]
	fn language_resolves() {
		assert_eq!(Language::Auto.resolve(Language::Turkish), Language::Turkish);
		assert_eq!(Language::Auto.resolve(Language::Auto), Language::English);
		assert_eq!(Language::English.resolve(Language::Turkish), Language::English);
		assert_eq!(Language::Turkish.resolve(Language::English), Language::Turkish);
	}
}
