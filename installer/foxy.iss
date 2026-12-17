; Foxy installer (Inno Setup 6.6+ or 7). Build it with scripts\build-release.ps1, or by hand:
;
;   ISCC.exe /DAppVersion=0.1.0 installer\foxy.iss
;
; Per-user by default (no admin prompt): installs to %LOCALAPPDATA%\Programs\Foxy. A small dialog lets admins
; choose "all users" instead (Program Files). The wizard art is drawn by brand\foxy\tools\installer_art.py.

#if VER < EncodeVer(6, 6, 0)
  #error Foxy's installer needs Inno Setup 6.6 or newer (dark wizard, PNG art). Install it: winget install --id JRSoftware.InnoSetup.7 -e
#endif

#ifndef SourceExe
  #define SourceExe AddBackslash(SourcePath) + "..\target\release\foxy.exe"
#endif
#if !FileExists(SourceExe)
  #error foxy.exe not found. Build it first: cargo build --release -p foxy (or pass /DSourceExe=path\to\foxy.exe)
#endif
#ifndef AppVersion
  ; Falls back to the exe's own version resource, when it has one.
  #define AppVersion GetVersionNumbersString(SourceExe)
#endif
#if AppVersion == ""
  #error No version. Pass /DAppVersion=x.y.z (scripts\build-release.ps1 reads it from Cargo.toml).
#endif
#ifndef AppNumericVersion
  #define AppNumericVersion AppVersion
#endif
#ifndef OutputDir
  #define OutputDir AddBackslash(SourcePath) + "..\dist"
#endif
; Offline speech-to-text (sherpa-onnx runtime + int8 model), fetched and SHA-256 verified by
; scripts\build-release.ps1 into .cache\voice. Pass /DNoVoice to build an installer without it (voice then
; downloads on first use).
#ifndef NoVoice
  #ifndef VoiceDir
    #define VoiceDir AddBackslash(SourcePath) + "..\.cache\voice"
  #endif
  #if !FileExists(AddBackslash(VoiceDir) + "sherpa-onnx-c-api.dll")
    #error The offline voice engine is missing. Run scripts\build-release.ps1 (it fetches it), or pass /DNoVoice
  #endif
#endif

#define Art AddBackslash(SourcePath) + "..\brand\foxy\installer\"
#define FoxyMutex "Local\FoxyAgent-1"

[Setup]
; Never change AppId: it is how upgrades and the uninstaller find an existing install.
AppId={{B0207CDB-ADF8-4454-9895-44221361CBA8}
AppName=Foxy
AppVersion={#AppVersion}
AppVerName=Foxy {#AppVersion}
AppPublisher=Foxy
AppCopyright=Copyright (C) Foxy contributors. Apache-2.0.
VersionInfoVersion={#AppNumericVersion}
VersionInfoProductName=Foxy
VersionInfoDescription=Foxy Setup
#ifdef AppURL
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
#endif

; Per-user install with no questions and no UAC prompt; admins can still install for all users with /ALLUSERS.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline
DefaultDirName={autopf}\Foxy
DefaultGroupName=Foxy
DisableProgramGroupPage=yes
DisableDirPage=yes
DisableReadyPage=yes
; The welcome page carries Foxy's big wizard art.
DisableWelcomePage=no
UsePreviousTasks=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1809 or later (per-monitor DPI v2, modern UI Automation).
MinVersion=10.0.17763

; Upgrades: Windows Restart Manager closes a running Foxy (and any `foxy mcp` server) holding foxy.exe.
; Foxy keeps no unsaved documents, so "force" is safe; the Finished page offers to start it again.
CloseApplications=force
RestartApplications=no
; The uninstaller may remove FOXY_* variables and a PATH entry: tell Explorer to reload the environment.
ChangesEnvironment=yes

; Look: the built-in dark wizard, matching Foxy's dark art. Images exist for every DPI scale; Setup picks the best
; match. (No WizardBackColor: setting it switches Inno Setup 7 to its light "windows11" custom style.)
WizardStyle=modern dark
WizardImageFile={#Art}wizard-100.png,{#Art}wizard-125.png,{#Art}wizard-150.png,{#Art}wizard-175.png,{#Art}wizard-200.png,{#Art}wizard-225.png,{#Art}wizard-250.png
WizardSmallImageFile={#Art}small-100.png,{#Art}small-125.png,{#Art}small-150.png,{#Art}small-175.png,{#Art}small-200.png,{#Art}small-250.png
WizardImageBackColor=#1F1E1D
SetupIconFile=foxy.ico
UninstallDisplayIcon={app}\foxy.ico
UninstallDisplayName=Foxy
ShowLanguageDialog=yes
LanguageDetectionMethod=uilanguage

OutputDir={#OutputDir}
OutputBaseFilename=Foxy-{#AppVersion}-setup
Compression=lzma2/ultra64
SolidCompression=yes
LZMAUseSeparateProcess=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "ar"; MessagesFile: "compiler:Languages\Arabic.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "pt"; MessagesFile: "compiler:Languages\Portuguese.isl"
Name: "nl"; MessagesFile: "compiler:Languages\Dutch.isl"
Name: "pl"; MessagesFile: "compiler:Languages\Polish.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "uk"; MessagesFile: "compiler:Languages\Ukrainian.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"

[Messages]
en.WelcomeLabel1=Hi, I'm Foxy!
en.WelcomeLabel2=I'll move into your PC in a few seconds. No admin rights needed.%n%nOnce I'm in, call me with my hotkey and tell me what you need: I see the screen, click and type like a person, and I always ask before anything risky.
en.FinishedHeadingLabel=All set!
en.FinishedLabel=Foxy is installed. Look for the little fox in the system tray, next to the clock, and use the hotkey whenever you need a hand.
en.FinishedLabelNoIcons=Foxy is installed. Look for the little fox in the system tray, next to the clock, and use the hotkey whenever you need a hand.
fr.WelcomeLabel1=Salut, moi c'est Foxy !
fr.WelcomeLabel2=Je m'installe sur ton PC en quelques secondes, sans droits administrateur.%n%nEnsuite, appelle-moi avec mon raccourci et dis-moi ce dont tu as besoin : je vois l'écran, je clique et je tape comme une personne, et je demande toujours avant toute action risquée.
fr.FinishedHeadingLabel=C'est prêt !
fr.FinishedLabel=Foxy est installé. Cherche le petit renard dans la zone de notification, près de l'horloge, et utilise le raccourci dès que tu as besoin d'un coup de patte.
fr.FinishedLabelNoIcons=Foxy est installé. Cherche le petit renard dans la zone de notification, près de l'horloge, et utilise le raccourci dès que tu as besoin d'un coup de patte.
ar.WelcomeLabel1=مرحبًا، أنا Foxy!
ar.WelcomeLabel2=سأستقر على حاسوبك في ثوانٍ، دون الحاجة إلى صلاحيات المسؤول.%n%nبعدها نادِني باختصار لوحة المفاتيح وأخبرني بما تحتاجه: أرى الشاشة، وأنقر وأكتب مثل الإنسان، وأسألك دائمًا قبل أي خطوة حساسة.
ar.FinishedHeadingLabel=كل شيء جاهز!
ar.FinishedLabel=تم تثبيت Foxy. ابحث عن الثعلب الصغير في منطقة الإعلامات بجانب الساعة، واستخدم الاختصار متى احتجت إلى مساعدة.
ar.FinishedLabelNoIcons=تم تثبيت Foxy. ابحث عن الثعلب الصغير في منطقة الإعلامات بجانب الساعة، واستخدم الاختصار متى احتجت إلى مساعدة.
de.WelcomeLabel1=Hallo, ich bin Foxy!
de.WelcomeLabel2=Ich ziehe in wenigen Sekunden auf deinem PC ein, ganz ohne Administratorrechte.%n%nDanach rufst du mich mit meinem Tastenkürzel und sagst mir, was du brauchst: Ich sehe den Bildschirm, klicke und tippe wie ein Mensch und frage immer, bevor ich etwas Riskantes tue.
de.FinishedHeadingLabel=Alles bereit!
de.FinishedLabel=Foxy ist installiert. Den kleinen Fuchs findest du im Infobereich neben der Uhr. Nutze das Tastenkürzel, wann immer du Hilfe brauchst.
de.FinishedLabelNoIcons=Foxy ist installiert. Den kleinen Fuchs findest du im Infobereich neben der Uhr. Nutze das Tastenkürzel, wann immer du Hilfe brauchst.
es.WelcomeLabel1=¡Hola, soy Foxy!
es.WelcomeLabel2=Me instalo en tu PC en unos segundos, sin permisos de administrador.%n%nDespués, llámame con mi atajo de teclado y dime qué necesitas: veo la pantalla, hago clic y escribo como una persona, y siempre pregunto antes de hacer algo arriesgado.
es.FinishedHeadingLabel=¡Todo listo!
es.FinishedLabel=Foxy está instalado. Busca el pequeño zorro en el área de notificación, junto al reloj, y usa el atajo cuando necesites una mano.
es.FinishedLabelNoIcons=Foxy está instalado. Busca el pequeño zorro en el área de notificación, junto al reloj, y usa el atajo cuando necesites una mano.
it.WelcomeLabel1=Ciao, sono Foxy!
it.WelcomeLabel2=Mi installo sul tuo PC in pochi secondi, senza diritti di amministratore.%n%nPoi chiamami con la mia scorciatoia da tastiera e dimmi cosa ti serve: vedo lo schermo, clicco e scrivo come una persona e chiedo sempre prima di fare qualcosa di rischioso.
it.FinishedHeadingLabel=Tutto pronto!
it.FinishedLabel=Foxy è installato. Cerca la piccola volpe nell'area di notifica, accanto all'orologio, e usa la scorciatoia quando ti serve una mano.
it.FinishedLabelNoIcons=Foxy è installato. Cerca la piccola volpe nell'area di notifica, accanto all'orologio, e usa la scorciatoia quando ti serve una mano.
ptbr.WelcomeLabel1=Oi, eu sou o Foxy!
ptbr.WelcomeLabel2=Vou me instalar no seu PC em poucos segundos, sem precisar de direitos de administrador.%n%nDepois, me chame com meu atalho de teclado e diga do que você precisa: eu vejo a tela, clico e digito como uma pessoa e sempre pergunto antes de qualquer ação arriscada.
ptbr.FinishedHeadingLabel=Tudo pronto!
ptbr.FinishedLabel=O Foxy está instalado. Procure a raposinha na área de notificação, ao lado do relógio, e use o atalho sempre que precisar de uma ajuda.
ptbr.FinishedLabelNoIcons=O Foxy está instalado. Procure a raposinha na área de notificação, ao lado do relógio, e use o atalho sempre que precisar de uma ajuda.
pt.WelcomeLabel1=Olá, eu sou o Foxy!
pt.WelcomeLabel2=Vou instalar-me no teu PC em poucos segundos, sem direitos de administrador.%n%nDepois, chama-me com o meu atalho de teclado e diz-me do que precisas: vejo o ecrã, clico e escrevo como uma pessoa e pergunto sempre antes de qualquer ação arriscada.
pt.FinishedHeadingLabel=Está tudo pronto!
pt.FinishedLabel=O Foxy está instalado. Procura a pequena raposa na área de notificação, junto ao relógio, e usa o atalho sempre que precisares de ajuda.
pt.FinishedLabelNoIcons=O Foxy está instalado. Procura a pequena raposa na área de notificação, junto ao relógio, e usa o atalho sempre que precisares de ajuda.
nl.WelcomeLabel1=Hoi, ik ben Foxy!
nl.WelcomeLabel2=Ik installeer me in een paar seconden op je pc, zonder beheerdersrechten.%n%nRoep me daarna op met mijn sneltoets en vertel wat je nodig hebt: ik zie het scherm, klik en typ zoals een mens en vraag altijd eerst voordat ik iets riskants doe.
nl.FinishedHeadingLabel=Helemaal klaar!
nl.FinishedLabel=Foxy is geïnstalleerd. Zoek het kleine vosje in het systeemvak naast de klok en gebruik de sneltoets wanneer je hulp nodig hebt.
nl.FinishedLabelNoIcons=Foxy is geïnstalleerd. Zoek het kleine vosje in het systeemvak naast de klok en gebruik de sneltoets wanneer je hulp nodig hebt.
pl.WelcomeLabel1=Cześć, jestem Foxy!
pl.WelcomeLabel2=Zainstaluję się na Twoim komputerze w kilka sekund, bez uprawnień administratora.%n%nPotem wywołaj mnie skrótem klawiszowym i powiedz, czego potrzebujesz: widzę ekran, klikam i piszę jak człowiek, a przed każdą ryzykowną czynnością zawsze pytam.
pl.FinishedHeadingLabel=Wszystko gotowe!
pl.FinishedLabel=Foxy jest zainstalowany. Szukaj małego lisa w zasobniku systemowym obok zegara i używaj skrótu, gdy tylko potrzebujesz pomocy.
pl.FinishedLabelNoIcons=Foxy jest zainstalowany. Szukaj małego lisa w zasobniku systemowym obok zegara i używaj skrótu, gdy tylko potrzebujesz pomocy.
ru.WelcomeLabel1=Привет, я Foxy!
ru.WelcomeLabel2=Я установлюсь на ваш компьютер за пару секунд, без прав администратора.%n%nПотом вызовите меня сочетанием клавиш и скажите, что нужно: я вижу экран, нажимаю и печатаю как человек и всегда спрашиваю перед рискованными действиями.
ru.FinishedHeadingLabel=Всё готово!
ru.FinishedLabel=Foxy установлен. Ищите маленького лиса в области уведомлений рядом с часами и нажимайте сочетание клавиш, когда понадобится помощь.
ru.FinishedLabelNoIcons=Foxy установлен. Ищите маленького лиса в области уведомлений рядом с часами и нажимайте сочетание клавиш, когда понадобится помощь.
uk.WelcomeLabel1=Привіт, я Foxy!
uk.WelcomeLabel2=Я встановлюся на ваш комп'ютер за кілька секунд, без прав адміністратора.%n%nПотім викличте мене поєднанням клавіш і скажіть, що потрібно: я бачу екран, натискаю й друкую як людина і завжди питаю перед ризикованими діями.
uk.FinishedHeadingLabel=Усе готово!
uk.FinishedLabel=Foxy встановлено. Шукайте маленького лиса в області сповіщень біля годинника й натискайте поєднання клавіш, коли знадобиться допомога.
uk.FinishedLabelNoIcons=Foxy встановлено. Шукайте маленького лиса в області сповіщень біля годинника й натискайте поєднання клавіш, коли знадобиться допомога.
tr.WelcomeLabel1=Merhaba, ben Foxy!
tr.WelcomeLabel2=Birkaç saniye içinde bilgisayarına yerleşeceğim, yönetici izni gerekmez.%n%nSonra beni kısayol tuşumla çağır ve neye ihtiyacın olduğunu söyle: ekranı görürüm, bir insan gibi tıklar ve yazarım, riskli bir şey yapmadan önce her zaman sorarım.
tr.FinishedHeadingLabel=Her şey hazır!
tr.FinishedLabel=Foxy kuruldu. Küçük tilkiyi saatin yanındaki bildirim alanında bulabilirsin; yardıma ihtiyacın olduğunda kısayolu kullan.
tr.FinishedLabelNoIcons=Foxy kuruldu. Küçük tilkiyi saatin yanındaki bildirim alanında bulabilirsin; yardıma ihtiyacın olduğunda kısayolu kullan.
ja.WelcomeLabel1=こんにちは、Foxy です！
ja.WelcomeLabel2=数秒であなたの PC にインストールします。管理者権限は必要ありません。%n%nインストール後はショートカットキーで呼び出して、やりたいことを伝えてください。画面を見て、人と同じようにクリックや入力を行い、リスクのある操作の前には必ず確認します。
ja.FinishedHeadingLabel=準備完了！
ja.FinishedLabel=Foxy のインストールが完了しました。時計の横の通知領域にいる小さなキツネが目印です。手伝ってほしいときはいつでもショートカットキーを押してください。
ja.FinishedLabelNoIcons=Foxy のインストールが完了しました。時計の横の通知領域にいる小さなキツネが目印です。手伝ってほしいときはいつでもショートカットキーを押してください。
ko.WelcomeLabel1=안녕하세요, 저는 Foxy예요!
ko.WelcomeLabel2=몇 초 만에 PC에 설치되며 관리자 권한은 필요 없어요.%n%n설치 후 단축키로 저를 불러 필요한 일을 말씀해 주세요. 화면을 보고 사람처럼 클릭하고 입력하며, 위험할 수 있는 작업 전에는 항상 먼저 여쭤봐요.
ko.FinishedHeadingLabel=준비 완료!
ko.FinishedLabel=Foxy가 설치되었어요. 시계 옆 알림 영역에서 작은 여우를 찾아보시고, 도움이 필요할 때 언제든 단축키를 누르세요.
ko.FinishedLabelNoIcons=Foxy가 설치되었어요. 시계 옆 알림 영역에서 작은 여우를 찾아보시고, 도움이 필요할 때 언제든 단축키를 누르세요.
zhcn.WelcomeLabel1=你好，我是 Foxy！
zhcn.WelcomeLabel2=我会在几秒钟内装进你的电脑，无需管理员权限。%n%n之后用快捷键叫我，告诉我你需要什么：我能看到屏幕，像人一样点击和输入，遇到有风险的操作一定会先问你。
zhcn.FinishedHeadingLabel=一切就绪！
zhcn.FinishedLabel=Foxy 已安装。在时钟旁边的通知区域找到那只小狐狸，需要帮忙时随时按快捷键。
zhcn.FinishedLabelNoIcons=Foxy 已安装。在时钟旁边的通知区域找到那只小狐狸，需要帮忙时随时按快捷键。
zhtw.WelcomeLabel1=你好，我是 Foxy！
zhtw.WelcomeLabel2=我會在幾秒鐘內安裝到你的電腦，不需要系統管理員權限。%n%n之後用快速鍵叫我，告訴我你需要什麼：我能看到螢幕，像人一樣點選和輸入，遇到有風險的操作一定會先問你。
zhtw.FinishedHeadingLabel=一切就緒！
zhtw.FinishedLabel=Foxy 已安裝。在時鐘旁的通知區域找到那隻小狐狸，需要幫忙時隨時按快速鍵。
zhtw.FinishedLabelNoIcons=Foxy 已安裝。在時鐘旁的通知區域找到那隻小狐狸，需要幫忙時隨時按快速鍵。

[CustomMessages]
en.TaskShortcuts=Shortcuts:
en.TaskStartup=Start Foxy when I sign in
en.TaskPath=Add foxy to PATH (for "foxy do", "foxy mcp" in a terminal)
en.StartupGroup=Startup:
en.AdvancedGroup=For developers:
en.CloseFoxyUninstall=Foxy is running. Close Foxy and uninstall it?
en.RemoveData=Also remove your Foxy settings and saved model keys?%n%nThis deletes the FOXY_* environment variables (like FOXY_API_KEY) and Foxy's data folders. Shared keys such as GROQ_API_KEY or OPENAI_API_KEY are kept, since other apps may use them.%n%nChoose No to keep them for a later reinstall.
fr.TaskShortcuts=Raccourcis :
fr.TaskStartup=Lancer Foxy à l'ouverture de ma session
fr.TaskPath=Ajouter foxy au PATH (pour « foxy do », « foxy mcp » dans un terminal)
fr.StartupGroup=Démarrage :
fr.AdvancedGroup=Pour les développeurs :
fr.CloseFoxyUninstall=Foxy est en cours d'exécution. Fermer Foxy et le désinstaller ?
fr.RemoveData=Supprimer aussi tes réglages Foxy et tes clés de modèle enregistrées ?%n%nCela efface les variables d'environnement FOXY_* (comme FOXY_API_KEY) et les dossiers de données de Foxy. Les clés partagées comme GROQ_API_KEY ou OPENAI_API_KEY sont conservées, car d'autres applications peuvent les utiliser.%n%nChoisis Non pour les garder en vue d'une réinstallation.
ar.TaskShortcuts=الاختصارات:
ar.TaskStartup=تشغيل Foxy عند تسجيل الدخول
ar.TaskPath=إضافة foxy إلى PATH (لاستخدام "foxy do" و"foxy mcp" في الطرفية)
ar.StartupGroup=بدء التشغيل:
ar.AdvancedGroup=للمطورين:
ar.CloseFoxyUninstall=Foxy قيد التشغيل. هل تريد إغلاقه وإلغاء تثبيته؟
ar.RemoveData=هل تريد أيضًا حذف إعدادات Foxy ومفاتيح النماذج المحفوظة؟%n%nسيؤدي ذلك إلى حذف متغيرات البيئة FOXY_* (مثل FOXY_API_KEY) ومجلدات بيانات Foxy. تبقى المفاتيح المشتركة مثل GROQ_API_KEY أو OPENAI_API_KEY لأن تطبيقات أخرى قد تستخدمها.%n%nاختر "لا" للاحتفاظ بها لإعادة تثبيت لاحقة.
de.TaskShortcuts=Verknüpfungen:
de.TaskStartup=Foxy bei der Anmeldung starten
de.TaskPath=foxy zum PATH hinzufügen (für "foxy do", "foxy mcp" im Terminal)
de.StartupGroup=Autostart:
de.AdvancedGroup=Für Entwickler:
de.CloseFoxyUninstall=Foxy läuft gerade. Foxy schließen und deinstallieren?
de.RemoveData=Auch deine Foxy-Einstellungen und gespeicherten Modellschlüssel entfernen?%n%nDabei werden die FOXY_*-Umgebungsvariablen (z. B. FOXY_API_KEY) und Foxys Datenordner gelöscht. Gemeinsame Schlüssel wie GROQ_API_KEY oder OPENAI_API_KEY bleiben erhalten, da andere Apps sie nutzen können.%n%nWähle Nein, um sie für eine spätere Neuinstallation zu behalten.
es.TaskShortcuts=Accesos directos:
es.TaskStartup=Iniciar Foxy al iniciar sesión
es.TaskPath=Añadir foxy al PATH (para "foxy do", "foxy mcp" en una terminal)
es.StartupGroup=Inicio:
es.AdvancedGroup=Para desarrolladores:
es.CloseFoxyUninstall=Foxy se está ejecutando. ¿Cerrar Foxy y desinstalarlo?
es.RemoveData=¿Eliminar también tus ajustes de Foxy y las claves de modelo guardadas?%n%nEsto borra las variables de entorno FOXY_* (como FOXY_API_KEY) y las carpetas de datos de Foxy. Las claves compartidas como GROQ_API_KEY u OPENAI_API_KEY se conservan, porque otras aplicaciones pueden usarlas.%n%nElige No para conservarlas para una reinstalación.
it.TaskShortcuts=Collegamenti:
it.TaskStartup=Avvia Foxy all'accesso
it.TaskPath=Aggiungi foxy al PATH (per "foxy do", "foxy mcp" nel terminale)
it.StartupGroup=Avvio:
it.AdvancedGroup=Per sviluppatori:
it.CloseFoxyUninstall=Foxy è in esecuzione. Chiudere Foxy e disinstallarlo?
it.RemoveData=Rimuovere anche le impostazioni di Foxy e le chiavi dei modelli salvate?%n%nVerranno eliminate le variabili d'ambiente FOXY_* (come FOXY_API_KEY) e le cartelle dati di Foxy. Le chiavi condivise come GROQ_API_KEY o OPENAI_API_KEY vengono mantenute, perché altre app potrebbero usarle.%n%nScegli No per conservarle per una reinstallazione.
ptbr.TaskShortcuts=Atalhos:
ptbr.TaskStartup=Iniciar o Foxy quando eu entrar no Windows
ptbr.TaskPath=Adicionar o foxy ao PATH (para "foxy do", "foxy mcp" no terminal)
ptbr.StartupGroup=Inicialização:
ptbr.AdvancedGroup=Para desenvolvedores:
ptbr.CloseFoxyUninstall=O Foxy está em execução. Fechar o Foxy e desinstalá-lo?
ptbr.RemoveData=Remover também as configurações do Foxy e as chaves de modelo salvas?%n%nIsso apaga as variáveis de ambiente FOXY_* (como FOXY_API_KEY) e as pastas de dados do Foxy. Chaves compartilhadas como GROQ_API_KEY ou OPENAI_API_KEY são mantidas, pois outros aplicativos podem usá-las.%n%nEscolha Não para mantê-las para uma reinstalação.
pt.TaskShortcuts=Atalhos:
pt.TaskStartup=Iniciar o Foxy quando inicio sessão
pt.TaskPath=Adicionar o foxy ao PATH (para "foxy do", "foxy mcp" num terminal)
pt.StartupGroup=Arranque:
pt.AdvancedGroup=Para programadores:
pt.CloseFoxyUninstall=O Foxy está em execução. Fechar o Foxy e desinstalá-lo?
pt.RemoveData=Remover também as definições do Foxy e as chaves de modelo guardadas?%n%nIsto apaga as variáveis de ambiente FOXY_* (como FOXY_API_KEY) e as pastas de dados do Foxy. As chaves partilhadas como GROQ_API_KEY ou OPENAI_API_KEY são mantidas, pois outras aplicações podem usá-las.%n%nEscolhe Não para as manter para uma reinstalação.
nl.TaskShortcuts=Snelkoppelingen:
nl.TaskStartup=Foxy starten wanneer ik me aanmeld
nl.TaskPath=foxy aan PATH toevoegen (voor "foxy do", "foxy mcp" in een terminal)
nl.StartupGroup=Opstarten:
nl.AdvancedGroup=Voor ontwikkelaars:
nl.CloseFoxyUninstall=Foxy is actief. Foxy sluiten en verwijderen?
nl.RemoveData=Ook je Foxy-instellingen en opgeslagen modelsleutels verwijderen?%n%nDit wist de FOXY_*-omgevingsvariabelen (zoals FOXY_API_KEY) en de gegevensmappen van Foxy. Gedeelde sleutels zoals GROQ_API_KEY of OPENAI_API_KEY blijven bewaard, omdat andere apps ze kunnen gebruiken.%n%nKies Nee om ze te bewaren voor een latere herinstallatie.
pl.TaskShortcuts=Skróty:
pl.TaskStartup=Uruchamiaj Foxy po zalogowaniu
pl.TaskPath=Dodaj foxy do PATH (dla "foxy do", "foxy mcp" w terminalu)
pl.StartupGroup=Autostart:
pl.AdvancedGroup=Dla programistów:
pl.CloseFoxyUninstall=Foxy jest uruchomiony. Zamknąć Foxy i go odinstalować?
pl.RemoveData=Usunąć także ustawienia Foxy i zapisane klucze modeli?%n%nSpowoduje to usunięcie zmiennych środowiskowych FOXY_* (np. FOXY_API_KEY) i folderów danych Foxy. Wspólne klucze, takie jak GROQ_API_KEY czy OPENAI_API_KEY, zostaną zachowane, bo mogą ich używać inne aplikacje.%n%nWybierz Nie, aby zachować je na wypadek ponownej instalacji.
ru.TaskShortcuts=Ярлыки:
ru.TaskStartup=Запускать Foxy при входе в систему
ru.TaskPath=Добавить foxy в PATH (для "foxy do", "foxy mcp" в терминале)
ru.StartupGroup=Автозапуск:
ru.AdvancedGroup=Для разработчиков:
ru.CloseFoxyUninstall=Foxy запущен. Закрыть Foxy и удалить его?
ru.RemoveData=Удалить также настройки Foxy и сохранённые ключи моделей?%n%nБудут удалены переменные среды FOXY_* (например, FOXY_API_KEY) и папки данных Foxy. Общие ключи, такие как GROQ_API_KEY или OPENAI_API_KEY, сохранятся, так как их могут использовать другие приложения.%n%nВыберите «Нет», чтобы сохранить их для повторной установки.
uk.TaskShortcuts=Ярлики:
uk.TaskStartup=Запускати Foxy під час входу
uk.TaskPath=Додати foxy до PATH (для "foxy do", "foxy mcp" у терміналі)
uk.StartupGroup=Автозапуск:
uk.AdvancedGroup=Для розробників:
uk.CloseFoxyUninstall=Foxy запущено. Закрити Foxy і видалити його?
uk.RemoveData=Видалити також налаштування Foxy і збережені ключі моделей?%n%nБуде видалено змінні середовища FOXY_* (наприклад, FOXY_API_KEY) і папки даних Foxy. Спільні ключі, як-от GROQ_API_KEY чи OPENAI_API_KEY, залишаться, бо їх можуть використовувати інші програми.%n%nОберіть «Ні», щоб зберегти їх для повторного встановлення.
tr.TaskShortcuts=Kısayollar:
tr.TaskStartup=Oturum açtığımda Foxy'yi başlat
tr.TaskPath=foxy'yi PATH'e ekle (terminalde "foxy do", "foxy mcp" için)
tr.StartupGroup=Başlangıç:
tr.AdvancedGroup=Geliştiriciler için:
tr.CloseFoxyUninstall=Foxy çalışıyor. Foxy kapatılıp kaldırılsın mı?
tr.RemoveData=Foxy ayarların ve kayıtlı model anahtarların da silinsin mi?%n%nBu işlem FOXY_* ortam değişkenlerini (FOXY_API_KEY gibi) ve Foxy'nin veri klasörlerini siler. GROQ_API_KEY veya OPENAI_API_KEY gibi ortak anahtarlar, başka uygulamalar kullanabileceği için korunur.%n%nSonraki bir kurulum için saklamak istersen Hayır'ı seç.
ja.TaskShortcuts=ショートカット:
ja.TaskStartup=サインイン時に Foxy を起動する
ja.TaskPath=foxy を PATH に追加する (ターミナルで "foxy do"、"foxy mcp" を使うため)
ja.StartupGroup=スタートアップ:
ja.AdvancedGroup=開発者向け:
ja.CloseFoxyUninstall=Foxy が実行中です。Foxy を終了してアンインストールしますか？
ja.RemoveData=Foxy の設定と保存済みのモデルキーも削除しますか？%n%nFOXY_* 環境変数 (FOXY_API_KEY など) と Foxy のデータフォルダーが削除されます。GROQ_API_KEY や OPENAI_API_KEY などの共有キーは、ほかのアプリが使っている可能性があるため残します。%n%n再インストールのために残す場合は [いいえ] を選んでください。
ko.TaskShortcuts=바로 가기:
ko.TaskStartup=로그인할 때 Foxy 시작
ko.TaskPath=foxy를 PATH에 추가 (터미널에서 "foxy do", "foxy mcp" 사용)
ko.StartupGroup=시작 프로그램:
ko.AdvancedGroup=개발자용:
ko.CloseFoxyUninstall=Foxy가 실행 중입니다. Foxy를 종료하고 제거할까요?
ko.RemoveData=Foxy 설정과 저장된 모델 키도 삭제할까요?%n%nFOXY_* 환경 변수(예: FOXY_API_KEY)와 Foxy 데이터 폴더가 삭제됩니다. GROQ_API_KEY나 OPENAI_API_KEY 같은 공유 키는 다른 앱이 사용할 수 있으므로 유지됩니다.%n%n다시 설치할 때 쓰려면 [아니요]를 선택하세요.
zhcn.TaskShortcuts=快捷方式：
zhcn.TaskStartup=登录时启动 Foxy
zhcn.TaskPath=将 foxy 添加到 PATH（用于在终端中运行 "foxy do"、"foxy mcp"）
zhcn.StartupGroup=启动：
zhcn.AdvancedGroup=开发者选项：
zhcn.CloseFoxyUninstall=Foxy 正在运行。要关闭 Foxy 并卸载吗？
zhcn.RemoveData=同时删除 Foxy 的设置和已保存的模型密钥吗？%n%n这会删除 FOXY_* 环境变量（例如 FOXY_API_KEY）和 Foxy 的数据文件夹。GROQ_API_KEY、OPENAI_API_KEY 等共享密钥会保留，因为其他应用可能在使用。%n%n选择“否”可保留它们以便日后重新安装。
zhtw.TaskShortcuts=捷徑：
zhtw.TaskStartup=登入時啟動 Foxy
zhtw.TaskPath=將 foxy 加入 PATH（用於在終端機中執行 "foxy do"、"foxy mcp"）
zhtw.StartupGroup=啟動：
zhtw.AdvancedGroup=開發人員選項：
zhtw.CloseFoxyUninstall=Foxy 正在執行。要關閉 Foxy 並解除安裝嗎？
zhtw.RemoveData=同時刪除 Foxy 的設定和已儲存的模型金鑰嗎？%n%n這會刪除 FOXY_* 環境變數（例如 FOXY_API_KEY）和 Foxy 的資料夾。GROQ_API_KEY、OPENAI_API_KEY 等共用金鑰會保留，因為其他應用程式可能在使用。%n%n選擇「否」可保留它們以便日後重新安裝。

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:TaskShortcuts}"; Flags: unchecked
Name: "startup"; Description: "{cm:TaskStartup}"; GroupDescription: "{cm:StartupGroup}"; Flags: unchecked
Name: "addtopath"; Description: "{cm:TaskPath}"; GroupDescription: "{cm:AdvancedGroup}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "foxy.exe"; Flags: ignoreversion
Source: "foxy.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
#ifndef NoVoice
; Foxy looks in {app}\voice first. The download scratch folder is never shipped.
Source: "{#VoiceDir}\*"; Excludes: ".download"; DestDir: "{app}\voice"; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

[Icons]
Name: "{autoprograms}\Foxy"; Filename: "{app}\foxy.exe"; IconFilename: "{app}\foxy.ico"; Comment: "Foxy uses your PC like a person"
Name: "{autodesktop}\Foxy"; Filename: "{app}\foxy.exe"; IconFilename: "{app}\foxy.ico"; Comment: "Foxy uses your PC like a person"; Tasks: desktopicon

[Registry]
; "Start Foxy when I sign in": the current user's Run key (all users' when installed for all users).
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Foxy"; ValueData: """{app}\foxy.exe"""; Flags: uninsdeletevalue; Tasks: startup
; Unticking the task on an upgrade removes the old value.
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Foxy"; ValueType: none; Flags: deletevalue; Tasks: not startup
; PATH entry for the command line (foxy do / foxy mcp / foxy doctor).
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: UserPathNeedsApp
Root: HKLM; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: SystemPathNeedsApp
; The language picked on the first screen becomes Foxy's language (Settings can change it later; upgrades keep it).
Root: HKCU; Subkey: "Environment"; ValueType: string; ValueName: "FOXY_LANGUAGE"; ValueData: "{language}"; Flags: createvalueifdoesntexist

[Run]
Filename: "{app}\foxy.exe"; Description: "{cm:LaunchProgram,Foxy}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
const
  SPI_SETCURSORS = $0057;
  SysEnvKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

var
  RemoveUserData: Boolean;

{ Reloads the system cursor scheme, in case Foxy was closed while it was showing its own cursor.
  The installer is 32-bit (Inno's default), so a Longint pointer is right. }
function SystemParametersInfo(uiAction, uiParam: Cardinal; pvParam: Longint; fWinIni: Cardinal): Boolean;
  external 'SystemParametersInfoW@user32.dll stdcall';

procedure RestoreSystemCursors();
begin
  SystemParametersInfo(SPI_SETCURSORS, 0, 0, 0);
end;

{ True when the Path value under Key does not already contain the install folder. }
function PathNeedsApp(RootKey: Integer; Key: String): Boolean;
var
  Path: String;
begin
  if not RegQueryStringValue(RootKey, Key, 'Path', Path) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(ExpandConstant('{app}')) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

{ [Registry] checks: the per-user PATH for a per-user install, the system PATH for an all-users one. }
function UserPathNeedsApp(): Boolean;
begin
  Result := (not IsAdminInstallMode) and PathNeedsApp(HKEY_CURRENT_USER, 'Environment');
end;

function SystemPathNeedsApp(): Boolean;
begin
  Result := IsAdminInstallMode and PathNeedsApp(HKEY_LOCAL_MACHINE, SysEnvKey);
end;

{ Removes the install folder from the Path value under Key, if it is there. }
procedure RemoveAppFromPath(RootKey: Integer; Key: String);
var
  Path, App: String;
  P: Integer;
begin
  if not RegQueryStringValue(RootKey, Key, 'Path', Path) then
    exit;
  App := ExpandConstant('{app}');
  Path := ';' + Path + ';';
  P := Pos(';' + Uppercase(App) + ';', Uppercase(Path));
  if P = 0 then
    exit;
  Delete(Path, P, Length(App) + 1);
  { Strip the sentinels added above. }
  Path := Copy(Path, 2, Length(Path) - 2);
  if (Path = '') and (RootKey = HKEY_CURRENT_USER) then
    RegDeleteValue(RootKey, Key, 'Path')
  else
    RegWriteExpandStringValue(RootKey, Key, 'Path', Path);
end;

{ Deletes every FOXY_* variable from the user's saved environment. }
procedure RemoveFoxyVariables();
var
  Names: TArrayOfString;
  I: Integer;
begin
  if not RegGetValueNames(HKEY_CURRENT_USER, 'Environment', Names) then
    exit;
  for I := 0 to GetArrayLength(Names) - 1 do
    if Pos('FOXY_', Uppercase(Names[I])) = 1 then
      RegDeleteValue(HKEY_CURRENT_USER, 'Environment', Names[I]);
end;

procedure CloseFoxy();
var
  ResultCode: Integer;
begin
  { /T also ends child processes. A `foxy mcp` server started by another tool is closed too: it holds foxy.exe. }
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM foxy.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(400);
  RestoreSystemCursors();
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  { Restart Manager may just have closed a running Foxy on upgrade. }
  if CurStep = ssInstall then
    RestoreSystemCursors();
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  if CheckForMutexes('{#FoxyMutex}') then
  begin
    if UninstallSilent or
       (MsgBox(CustomMessage('CloseFoxyUninstall'), mbConfirmation, MB_YESNO) = IDYES) then
      CloseFoxy()
    else
      Result := False;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  case CurUninstallStep of
    usUninstall:
      begin
        { Ask before anything is removed. Silent uninstalls keep the user's settings and keys. }
        RemoveUserData := (not UninstallSilent) and
          (MsgBox(CustomMessage('RemoveData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES);
      end;
    usPostUninstall:
      begin
        { Always: Foxy's small UI state (window positions; never secrets) and the PATH entry, if any. }
        RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Foxy');
        RemoveAppFromPath(HKEY_CURRENT_USER, 'Environment');
        if IsAdminInstallMode then
          RemoveAppFromPath(HKEY_LOCAL_MACHINE, SysEnvKey);
        if RemoveUserData then
        begin
          RemoveFoxyVariables();
          DelTree(ExpandConstant('{userappdata}\Foxy'), True, True, True);
          DelTree(ExpandConstant('{localappdata}\Foxy'), True, True, True);
        end;
      end;
  end;
end;
