"""Generates the training set of Foxy's local decision model (crates/foxy-brain/data/router_train.tsv).

Each line: route <TAB> language <TAB> request. Routes:
  chat    greetings, thanks, how are you, goodbyes: one short answer, no PC
  answer  questions and maths that need no PC: one answer, no screen
  screen  about the window in front: read it, answer about it, or act on what is shown
  task    a job on the PC that starts by opening or changing something
  visual  games, boards, canvases, drawing: needs the pixels

The evaluation set (router_eval.tsv) is written by hand and never generated: it measures the model on
phrasings these templates don't contain. Run: python scripts/router_data.py  (deterministic, seeded).
"""

import random
import re
from pathlib import Path

R = random.Random(7)

APPS = {
    "en": ["Notepad", "Calculator", "Chrome", "Edge", "Word", "Excel", "Spotify", "Paint", "File Explorer", "Settings", "Outlook", "Teams", "VS Code", "Discord", "PowerPoint", "the Task Manager"],
    "fr": ["le Bloc-notes", "la calculatrice", "Chrome", "Edge", "Word", "Excel", "Spotify", "Paint", "l'explorateur de fichiers", "les paramètres", "Outlook", "Teams", "VS Code", "Discord", "PowerPoint", "le gestionnaire des tâches"],
    "de": ["den Editor", "den Rechner", "Chrome", "Edge", "Word", "Excel", "Spotify", "Paint", "den Explorer", "die Einstellungen", "Outlook", "Teams", "VS Code", "Discord", "PowerPoint", "den Task-Manager"],
    "es": ["el Bloc de notas", "la calculadora", "Chrome", "Edge", "Word", "Excel", "Spotify", "Paint", "el explorador de archivos", "la configuración", "Outlook", "Teams", "VS Code", "Discord", "PowerPoint", "el administrador de tareas"],
    "ar": ["المفكرة", "الآلة الحاسبة", "كروم", "إيدج", "وورد", "إكسل", "سبوتيفاي", "الرسام", "مستكشف الملفات", "الإعدادات", "أوتلوك", "تيمز", "في إس كود", "ديسكورد"],
    "it": ["il Blocco note", "la calcolatrice", "Chrome", "Word", "Excel", "Spotify", "Paint", "le impostazioni"],
    "pt": ["o Bloco de Notas", "a calculadora", "o Chrome", "o Word", "o Excel", "o Spotify", "o Paint", "as configurações"],
    "nl": ["Kladblok", "de rekenmachine", "Chrome", "Word", "Excel", "Spotify", "Paint", "de instellingen"],
}
THINGS = {
    "en": ["dark mode", "the volume", "bluetooth", "wifi", "night light", "the brightness"],
    "fr": ["le mode sombre", "le volume", "le bluetooth", "le wifi", "l'éclairage nocturne", "la luminosité"],
    "de": ["den Dunkelmodus", "die Lautstärke", "Bluetooth", "das WLAN", "das Nachtlicht", "die Helligkeit"],
    "es": ["el modo oscuro", "el volumen", "el bluetooth", "el wifi", "la luz nocturna", "el brillo"],
    "ar": ["الوضع الداكن", "مستوى الصوت", "البلوتوث", "الواي فاي", "الإضاءة الليلية", "السطوع"],
}
TOPICS = {
    "en": ["lofi music", "cat videos", "the weather in Paris", "cheap flights to Rome", "a pasta recipe", "Rust tutorials", "the news"],
    "fr": ["de la musique lofi", "des vidéos de chats", "la météo à Paris", "des vols pas chers pour Rome", "une recette de pâtes", "des tutoriels Rust", "les actualités"],
    "de": ["Lofi-Musik", "Katzenvideos", "das Wetter in Berlin", "günstige Flüge nach Rom", "ein Nudelrezept", "Rust-Tutorials", "die Nachrichten"],
    "es": ["música lofi", "vídeos de gatos", "el tiempo en Madrid", "vuelos baratos a Roma", "una receta de pasta", "tutoriales de Rust", "las noticias"],
    "ar": ["موسيقى هادئة", "فيديوهات القطط", "الطقس في القاهرة", "رحلات رخيصة إلى روما", "وصفة معكرونة", "دروس البرمجة", "الأخبار"],
}
NAMES = ["", "", " foxy", " Foxy", ", Foxy", " buddy", " Kira"]

T = {
    "chat": {
        "en": ["hi", "hello", "hey", "hey there", "good morning", "good evening", "good night", "thanks", "thank you", "thank you so much", "thanks a lot", "how are you", "how are you doing", "how's it going", "what's up", "bye", "goodbye", "see you later", "nice job", "you're awesome", "great work", "cool", "ok thanks", "perfect thanks", "love you", "you rock", "yo", "sup", "nice to meet you", "have a good day", "cheers", "you're the best", "good job", "lol", "haha nice"],
        "fr": ["salut", "bonjour", "coucou", "bonsoir", "bonne nuit", "merci", "merci beaucoup", "merci bien", "ça va", "comment ça va", "comment vas-tu", "tu vas bien", "quoi de neuf", "au revoir", "à plus", "à demain", "bravo", "t'es génial", "super merci", "parfait merci", "top", "bonne journée", "enchanté", "t'es le meilleur", "bien joué", "trop bien", "mdr", "ok merci", "c'est cool", "je t'adore"],
        "de": ["hallo", "hi", "guten morgen", "guten tag", "guten abend", "gute nacht", "danke", "danke schön", "vielen dank", "wie geht's", "wie geht es dir", "alles klar", "tschüss", "auf wiedersehen", "bis später", "bis morgen", "super", "gut gemacht", "du bist toll", "klasse danke", "perfekt danke", "servus", "moin", "schönen tag noch", "freut mich", "du bist der beste", "na", "hey wie läuft's"],
        "es": ["hola", "buenos días", "buenas tardes", "buenas noches", "gracias", "muchas gracias", "mil gracias", "qué tal", "cómo estás", "cómo te va", "adiós", "hasta luego", "hasta mañana", "nos vemos", "genial", "buen trabajo", "eres increíble", "perfecto gracias", "vale gracias", "que tengas un buen día", "encantado", "eres el mejor", "muy bien hecho", "qué pasa", "saludos", "chao"],
        "ar": ["مرحبا", "أهلا", "السلام عليكم", "صباح الخير", "مساء الخير", "تصبح على خير", "شكرا", "شكرا جزيلا", "كيف حالك", "كيف الحال", "مع السلامة", "إلى اللقاء", "أراك لاحقا", "أحسنت", "عمل رائع", "أنت رائع", "ممتاز شكرا", "يومك سعيد", "تشرفت بمعرفتك", "أنت الأفضل", "هلا", "مرحبا كيف حالك"],
        "it": ["ciao", "buongiorno", "buonasera", "grazie", "grazie mille", "come stai", "arrivederci", "a dopo", "bravo", "perfetto grazie"],
        "pt": ["olá", "oi", "bom dia", "boa tarde", "boa noite", "obrigado", "muito obrigado", "tudo bem", "como vai", "tchau", "até logo", "valeu"],
        "nl": ["hallo", "hoi", "goedemorgen", "goedenavond", "dank je", "dank je wel", "bedankt", "hoe gaat het", "doei", "tot ziens", "top bedankt"],
    },
    "answer": {
        "en": ["what is {n} times {m}", "how much is {n} plus {m}", "what's {n} divided by {m}", "what is the capital of {country}", "who wrote Hamlet", "explain how a rainbow forms", "what does API mean", "translate 'good morning' to Spanish", "tell me a joke", "what's the difference between RAM and storage", "how many days are in a leap year", "give me a synonym for happy", "how do I boil an egg", "what is photosynthesis", "convert {n} miles to kilometers", "what year did World War 2 end", "who is the president of France", "what is the square root of {n}", "how far is the moon", "write a haiku about foxes", "give me ideas for a birthday gift", "what is machine learning", "how do vaccines work", "what's a good name for a cat", "summarize the plot of Inception", "is a tomato a fruit", "what time is it", "what day is it today", "how do you say thank you in Japanese", "what's {n} percent of {m}", "why is the sky blue", "can you help me write a poem", "what should I cook tonight", "explain recursion simply", "who painted the Mona Lisa", "what are you", "who made you", "what can you do"],
        "fr": ["combien font {n} fois {m}", "combien fait {n} plus {m}", "quelle est la capitale de {country}", "qui a écrit Les Misérables", "explique comment se forme un arc-en-ciel", "que veut dire API", "traduis bonjour en anglais", "raconte-moi une blague", "quelle est la différence entre la RAM et le stockage", "combien de jours dans une année bissextile", "donne-moi un synonyme de content", "comment faire cuire un œuf", "c'est quoi la photosynthèse", "convertis {n} miles en kilomètres", "en quelle année a fini la seconde guerre mondiale", "qui est le président des États-Unis", "quelle est la racine carrée de {n}", "à quelle distance est la lune", "écris un haïku sur les renards", "donne-moi des idées de cadeau", "c'est quoi l'apprentissage automatique", "comment marchent les vaccins", "pourquoi le ciel est bleu", "quelle heure est-il", "on est quel jour", "comment on dit merci en japonais", "combien font {n} pour cent de {m}", "qu'est-ce que je pourrais cuisiner ce soir", "explique la récursivité simplement", "qui a peint la Joconde", "tu es quoi", "qui t'a créé", "qu'est-ce que tu sais faire"],
        "de": ["was ist {n} mal {m}", "wie viel ist {n} plus {m}", "was ist die Hauptstadt von {country}", "wer hat Faust geschrieben", "erkläre wie ein Regenbogen entsteht", "was bedeutet API", "übersetze guten Morgen ins Englische", "erzähl mir einen Witz", "was ist der Unterschied zwischen RAM und Speicher", "wie viele Tage hat ein Schaltjahr", "gib mir ein Synonym für glücklich", "wie kocht man ein Ei", "was ist Photosynthese", "rechne {n} Meilen in Kilometer um", "wann endete der zweite Weltkrieg", "wer ist der Bundeskanzler", "was ist die Wurzel aus {n}", "wie weit ist der Mond entfernt", "schreib ein Haiku über Füchse", "gib mir Geschenkideen", "was ist maschinelles Lernen", "wie funktionieren Impfstoffe", "warum ist der Himmel blau", "wie spät ist es", "welcher Tag ist heute", "wie sagt man danke auf Japanisch", "was sind {n} Prozent von {m}", "was soll ich heute kochen", "erkläre Rekursion einfach", "wer hat die Mona Lisa gemalt", "was bist du", "wer hat dich gemacht", "was kannst du"],
        "es": ["cuánto es {n} por {m}", "cuánto es {n} más {m}", "cuál es la capital de {country}", "quién escribió el Quijote", "explica cómo se forma un arcoíris", "qué significa API", "traduce buenos días al inglés", "cuéntame un chiste", "cuál es la diferencia entre RAM y almacenamiento", "cuántos días tiene un año bisiesto", "dame un sinónimo de feliz", "cómo se cuece un huevo", "qué es la fotosíntesis", "convierte {n} millas a kilómetros", "en qué año terminó la segunda guerra mundial", "quién es el presidente de Francia", "cuál es la raíz cuadrada de {n}", "a qué distancia está la luna", "escribe un haiku sobre zorros", "dame ideas para un regalo", "qué es el aprendizaje automático", "cómo funcionan las vacunas", "por qué el cielo es azul", "qué hora es", "qué día es hoy", "cómo se dice gracias en japonés", "cuánto es el {n} por ciento de {m}", "qué puedo cocinar esta noche", "explica la recursividad", "quién pintó la Mona Lisa", "qué eres", "quién te creó", "qué sabes hacer"],
        "ar": ["كم يساوي {n} ضرب {m}", "كم يساوي {n} زائد {m}", "ما هي عاصمة {country}", "من كتب رواية البؤساء", "اشرح كيف يتكون قوس قزح", "ماذا تعني كلمة API", "ترجم صباح الخير إلى الإنجليزية", "احكِ لي نكتة", "ما الفرق بين الذاكرة والتخزين", "كم يوما في السنة الكبيسة", "أعطني مرادفا لكلمة سعيد", "كيف أسلق بيضة", "ما هو التمثيل الضوئي", "حول {n} ميل إلى كيلومتر", "متى انتهت الحرب العالمية الثانية", "ما هو الجذر التربيعي لـ {n}", "كم تبعد القمر", "اكتب قصيدة قصيرة عن الثعالب", "أعطني أفكار هدايا", "ما هو تعلم الآلة", "لماذا السماء زرقاء", "كم الساعة الآن", "ما هو اليوم", "ماذا تستطيع أن تفعل", "من صنعك"],
        "it": ["quanto fa {n} per {m}", "qual è la capitale di {country}", "raccontami una barzelletta", "che cos'è la fotosintesi", "che ore sono", "perché il cielo è blu"],
        "pt": ["quanto é {n} vezes {m}", "qual é a capital de {country}", "me conta uma piada", "o que é fotossíntese", "que horas são", "por que o céu é azul"],
        "nl": ["hoeveel is {n} keer {m}", "wat is de hoofdstad van {country}", "vertel me een mop", "wat is fotosynthese", "hoe laat is het", "waarom is de lucht blauw"],
    },
    "screen": {
        "en": ["what's on my screen", "what is on the screen", "read this page", "read this for me", "summarize this article", "summarize this page", "what does this error say", "what does this message mean", "click the blue button", "click on the search bar", "click the first result", "close this tab", "close this window", "scroll down", "scroll to the bottom", "go back", "reload this page", "select all the text here", "copy this text", "what's the price on this page", "who sent this email", "reply to this message saying {txt}", "fill in this form with my name", "press the next button", "accept the cookies", "translate this page", "what's playing right now", "pause the video", "mute this video", "what is this window", "find the word {word} on this page", "zoom in", "maximize this window", "minimize this", "save this file", "click OK", "check the box", "uncheck the newsletter option", "what's in this folder", "open the first link", "rename this file to {word}", "type {txt} here", "what time does the video end", "explain this code", "is there a typo in this text", "what does this chart show"],
        "fr": ["qu'est-ce qu'il y a sur mon écran", "lis cette page", "lis-moi ça", "résume cet article", "résume cette page", "que dit cette erreur", "que veut dire ce message", "clique sur le bouton bleu", "clique sur la barre de recherche", "clique sur le premier résultat", "ferme cet onglet", "ferme cette fenêtre", "descends un peu", "défile jusqu'en bas", "reviens en arrière", "recharge la page", "sélectionne tout le texte", "copie ce texte", "quel est le prix sur cette page", "qui a envoyé ce mail", "réponds à ce message en disant {txt}", "remplis ce formulaire avec mon nom", "appuie sur suivant", "accepte les cookies", "traduis cette page", "qu'est-ce qui joue en ce moment", "mets la vidéo en pause", "coupe le son de cette vidéo", "c'est quoi cette fenêtre", "trouve le mot {word} sur cette page", "zoome", "agrandis cette fenêtre", "réduis ça", "enregistre ce fichier", "clique sur OK", "coche la case", "qu'est-ce qu'il y a dans ce dossier", "ouvre le premier lien", "renomme ce fichier en {word}", "écris {txt} ici", "explique ce code", "il y a une faute dans ce texte", "que montre ce graphique"],
        "de": ["was ist auf meinem Bildschirm", "lies diese Seite", "lies mir das vor", "fasse diesen Artikel zusammen", "fass die Seite zusammen", "was sagt dieser Fehler", "was bedeutet diese Meldung", "klick auf den blauen Knopf", "klick auf die Suchleiste", "klick auf das erste Ergebnis", "schließ diesen Tab", "schließ dieses Fenster", "scroll nach unten", "scroll ganz nach unten", "geh zurück", "lade die Seite neu", "markiere den ganzen Text", "kopiere diesen Text", "was kostet das auf dieser Seite", "wer hat diese Mail geschickt", "antworte auf diese Nachricht mit {txt}", "füll dieses Formular mit meinem Namen aus", "drück auf weiter", "akzeptiere die Cookies", "übersetze diese Seite", "was läuft gerade", "pausiere das Video", "schalte das Video stumm", "was ist das für ein Fenster", "finde das Wort {word} auf der Seite", "vergrößere das Fenster", "minimiere das", "speichere diese Datei", "klick auf OK", "setz das Häkchen", "was ist in diesem Ordner", "öffne den ersten Link", "benenne die Datei in {word} um", "schreib {txt} hier", "erkläre diesen Code", "ist da ein Tippfehler im Text"],
        "es": ["qué hay en mi pantalla", "lee esta página", "léeme esto", "resume este artículo", "resume esta página", "qué dice este error", "qué significa este mensaje", "haz clic en el botón azul", "haz clic en la barra de búsqueda", "pulsa el primer resultado", "cierra esta pestaña", "cierra esta ventana", "baja un poco", "desplázate hasta abajo", "vuelve atrás", "recarga la página", "selecciona todo el texto", "copia este texto", "cuál es el precio en esta página", "quién envió este correo", "responde a este mensaje diciendo {txt}", "rellena este formulario con mi nombre", "pulsa siguiente", "acepta las cookies", "traduce esta página", "qué está sonando ahora", "pausa el vídeo", "silencia este vídeo", "qué es esta ventana", "busca la palabra {word} en esta página", "maximiza esta ventana", "minimiza esto", "guarda este archivo", "haz clic en aceptar", "marca la casilla", "qué hay en esta carpeta", "abre el primer enlace", "cambia el nombre de este archivo a {word}", "escribe {txt} aquí", "explica este código", "hay alguna falta en este texto"],
        "ar": ["ماذا يوجد على شاشتي", "اقرأ هذه الصفحة", "اقرأ لي هذا", "لخص هذا المقال", "ماذا يقول هذا الخطأ", "ما معنى هذه الرسالة", "اضغط على الزر الأزرق", "اضغط على شريط البحث", "اضغط على النتيجة الأولى", "أغلق هذا التبويب", "أغلق هذه النافذة", "انزل للأسفل", "ارجع للخلف", "أعد تحميل الصفحة", "حدد كل النص", "انسخ هذا النص", "ما السعر في هذه الصفحة", "من أرسل هذا البريد", "رد على هذه الرسالة", "املأ هذا النموذج باسمي", "اضغط التالي", "اقبل ملفات تعريف الارتباط", "ترجم هذه الصفحة", "أوقف الفيديو مؤقتا", "اكتم صوت هذا الفيديو", "ما هذه النافذة", "احفظ هذا الملف", "اضغط موافق", "اشرح هذا الكود"],
        "it": ["cosa c'è sul mio schermo", "leggi questa pagina", "riassumi questo articolo", "chiudi questa scheda", "clicca sul pulsante blu"],
        "pt": ["o que tem na minha tela", "lê esta página", "resume este artigo", "fecha esta aba", "clica no botão azul"],
        "nl": ["wat staat er op mijn scherm", "lees deze pagina", "vat dit artikel samen", "sluit dit tabblad", "klik op de blauwe knop"],
    },
    "task": {
        "en": ["open {app}", "launch {app}", "start {app}", "open {app} and type {txt}", "open {app} and write a note about {topic}", "turn on {thing}", "turn off {thing}", "set {thing} to 30 percent", "play {topic} on youtube", "search google for {topic}", "look up {topic}", "find {topic} online", "create a folder called {word} on the desktop", "make a new folder named {word} in documents", "delete the file {word}.txt", "send an email to Anna about {topic}", "write an email to my boss", "go to youtube.com", "open my downloads folder", "show me my documents", "take a screenshot", "empty the recycle bin", "install vlc", "uninstall spotify", "change my wallpaper", "switch to {app}", "close {app}", "put {app} in full screen", "compute {n} times {m} in the calculator", "make a spreadsheet with {topic}", "add a meeting tomorrow at 3pm", "check my emails", "download {topic}", "copy the file {word} to the desktop", "move my screenshots to a new folder", "shut down the pc in an hour", "lock the screen", "connect to my headphones", "open a new tab and search {topic}", "book a table for two", "order a pizza", "print this document", "save the document as {word}.docx", "rename the folder {word}", "zip the folder {word}", "set an alarm for 7am", "start a timer for 10 minutes", "write {txt} in a new notepad"],
        "fr": ["ouvre {app}", "lance {app}", "démarre {app}", "ouvre {app} et écris {txt}", "ouvre {app} et écris une note sur {topic}", "active {thing}", "désactive {thing}", "mets {thing} à 30 pour cent", "mets {topic} sur youtube", "cherche {topic} sur google", "recherche {topic}", "trouve {topic} en ligne", "crée un dossier {word} sur le bureau", "fais un nouveau dossier appelé {word} dans documents", "supprime le fichier {word}.txt", "envoie un mail à Anna à propos de {topic}", "écris un mail à mon patron", "va sur youtube.com", "ouvre mon dossier téléchargements", "montre-moi mes documents", "fais une capture d'écran", "vide la corbeille", "installe vlc", "désinstalle spotify", "change mon fond d'écran", "passe sur {app}", "ferme {app}", "mets {app} en plein écran", "calcule {n} fois {m} dans la calculatrice", "fais un tableau avec {topic}", "ajoute une réunion demain à 15h", "regarde mes mails", "télécharge {topic}", "copie le fichier {word} sur le bureau", "éteins le pc dans une heure", "verrouille l'écran", "connecte mon casque", "ouvre un nouvel onglet et cherche {topic}", "imprime ce document", "enregistre le document sous {word}.docx", "renomme le dossier {word}", "mets un réveil à 7h", "lance un minuteur de 10 minutes", "écris {txt} dans un nouveau bloc-notes"],
        "de": ["öffne {app}", "starte {app}", "mach {app} auf", "öffne {app} und schreib {txt}", "öffne {app} und schreib eine Notiz über {topic}", "schalte {thing} ein", "schalte {thing} aus", "stell {thing} auf 30 Prozent", "spiel {topic} auf youtube", "such bei google nach {topic}", "suche {topic}", "finde {topic} im Internet", "erstelle einen Ordner {word} auf dem Desktop", "mach einen neuen Ordner namens {word} in Dokumente", "lösche die Datei {word}.txt", "schick Anna eine Mail über {topic}", "schreib eine Mail an meinen Chef", "geh auf youtube.com", "öffne meinen Downloads-Ordner", "zeig mir meine Dokumente", "mach einen Screenshot", "leere den Papierkorb", "installiere vlc", "deinstalliere spotify", "ändere mein Hintergrundbild", "wechsle zu {app}", "schließe {app}", "mach {app} im Vollbild", "rechne {n} mal {m} im Rechner", "mach eine Tabelle mit {topic}", "trag morgen um 15 Uhr ein Meeting ein", "schau meine Mails an", "lade {topic} herunter", "kopiere die Datei {word} auf den Desktop", "fahr den PC in einer Stunde herunter", "sperre den Bildschirm", "verbinde meine Kopfhörer", "öffne einen neuen Tab und such {topic}", "drucke dieses Dokument", "speichere das Dokument als {word}.docx", "stell einen Wecker auf 7 Uhr", "starte einen Timer für 10 Minuten", "schreib {txt} in einen neuen Editor"],
        "es": ["abre {app}", "inicia {app}", "arranca {app}", "abre {app} y escribe {txt}", "abre {app} y escribe una nota sobre {topic}", "activa {thing}", "desactiva {thing}", "pon {thing} al 30 por ciento", "pon {topic} en youtube", "busca {topic} en google", "busca {topic}", "encuentra {topic} en internet", "crea una carpeta llamada {word} en el escritorio", "haz una carpeta nueva {word} en documentos", "borra el archivo {word}.txt", "envía un correo a Anna sobre {topic}", "escribe un correo a mi jefe", "ve a youtube.com", "abre mi carpeta de descargas", "muéstrame mis documentos", "haz una captura de pantalla", "vacía la papelera", "instala vlc", "desinstala spotify", "cambia mi fondo de pantalla", "cambia a {app}", "cierra {app}", "pon {app} en pantalla completa", "calcula {n} por {m} en la calculadora", "haz una hoja de cálculo con {topic}", "añade una reunión mañana a las 3", "revisa mis correos", "descarga {topic}", "copia el archivo {word} al escritorio", "apaga el pc en una hora", "bloquea la pantalla", "conecta mis auriculares", "abre una pestaña nueva y busca {topic}", "imprime este documento", "guarda el documento como {word}.docx", "pon una alarma a las 7", "pon un temporizador de 10 minutos", "escribe {txt} en un bloc de notas nuevo"],
        "ar": ["افتح {app}", "شغل {app}", "افتح {app} واكتب {txt}", "فعّل {thing}", "أوقف {thing}", "اضبط {thing} على ثلاثين بالمئة", "شغل {topic} على يوتيوب", "ابحث في جوجل عن {topic}", "ابحث عن {topic}", "أنشئ مجلدا باسم {word} على سطح المكتب", "احذف الملف {word}", "أرسل بريدا إلى أنا عن {topic}", "اذهب إلى يوتيوب", "افتح مجلد التنزيلات", "خذ لقطة شاشة", "أفرغ سلة المحذوفات", "ثبت برنامج vlc", "غير خلفية الشاشة", "انتقل إلى {app}", "أغلق {app}", "احسب {n} ضرب {m} في الآلة الحاسبة", "أضف اجتماعا غدا الساعة الثالثة", "تحقق من بريدي", "قفل الشاشة", "اطبع هذا المستند", "اضبط منبها على السابعة", "شغل مؤقتا لعشر دقائق"],
        "it": ["apri {app}", "avvia {app}", "attiva {thing}", "cerca {topic} su google", "crea una cartella {word} sul desktop", "metti {topic} su youtube"],
        "pt": ["abre {app}", "inicia {app}", "ativa {thing}", "pesquisa {topic} no google", "cria uma pasta {word} na área de trabalho", "põe {topic} no youtube"],
        "nl": ["open {app}", "start {app}", "zet {thing} aan", "zoek {topic} op google", "maak een map {word} op het bureaublad", "speel {topic} af op youtube"],
    },
    "visual": {
        "en": ["play chess", "play chess against the computer", "make the next chess move", "move the knight to f3", "play e4", "play the move e2 to e4", "play tic tac toe", "play the game in the browser", "beat this level", "draw a cat in paint", "draw a house in paint", "draw a circle", "sketch a smiley face", "paint a sunset", "drag the red block to the left", "solve this sudoku", "play 2048", "click the red ball in the game", "what's the best move here", "play minesweeper", "draw a line from here to there", "color the square blue", "play the piano on screen", "move the slider puzzle piece", "whose turn is it in this game", "find the hidden object", "play snake", "make a drawing of a fox", "put a star in the canvas", "solve the puzzle on screen"],
        "fr": ["joue aux échecs", "joue aux échecs contre l'ordinateur", "joue le coup suivant", "déplace le cavalier en f3", "joue e4", "joue le coup e2 e4", "joue au morpion", "joue au jeu dans le navigateur", "finis ce niveau", "dessine un chat dans paint", "dessine une maison dans paint", "dessine un cercle", "fais un smiley", "peins un coucher de soleil", "glisse le bloc rouge à gauche", "résous ce sudoku", "joue à 2048", "clique sur la balle rouge dans le jeu", "c'est quoi le meilleur coup ici", "joue au démineur", "trace une ligne", "colorie le carré en bleu", "à qui de jouer dans cette partie", "joue au snake", "fais un dessin de renard", "résous le puzzle à l'écran"],
        "de": ["spiel Schach", "spiel Schach gegen den Computer", "mach den nächsten Schachzug", "zieh den Springer nach f3", "spiel e4", "spiel den Zug e2 e4", "spiel Tic Tac Toe", "spiel das Spiel im Browser", "schaff dieses Level", "mal eine Katze in Paint", "zeichne ein Haus in Paint", "zeichne einen Kreis", "mal einen Smiley", "mal einen Sonnenuntergang", "zieh den roten Block nach links", "löse dieses Sudoku", "spiel 2048", "klick auf den roten Ball im Spiel", "was ist hier der beste Zug", "spiel Minesweeper", "zeichne eine Linie", "mal das Quadrat blau an", "wer ist dran in diesem Spiel", "spiel Snake", "zeichne einen Fuchs", "löse das Rätsel auf dem Bildschirm"],
        "es": ["juega al ajedrez", "juega al ajedrez contra el ordenador", "haz la siguiente jugada", "mueve el caballo a f3", "juega e4", "juega la jugada e2 e4", "juega al tres en raya", "juega al juego del navegador", "pasa este nivel", "dibuja un gato en paint", "dibuja una casa en paint", "dibuja un círculo", "haz una carita sonriente", "pinta un atardecer", "arrastra el bloque rojo a la izquierda", "resuelve este sudoku", "juega al 2048", "haz clic en la bola roja del juego", "cuál es la mejor jugada aquí", "juega al buscaminas", "traza una línea", "pinta el cuadrado de azul", "de quién es el turno", "juega a la serpiente", "dibuja un zorro", "resuelve el puzle de la pantalla"],
        "ar": ["العب الشطرنج", "العب الشطرنج ضد الكمبيوتر", "قم بالنقلة التالية", "حرك الحصان إلى f3", "العب لعبة إكس أو", "العب اللعبة في المتصفح", "ارسم قطة في الرسام", "ارسم بيتا في الرسام", "ارسم دائرة", "ارسم وجها مبتسما", "اسحب المربع الأحمر إلى اليسار", "حل هذا السودوكو", "العب 2048", "ما هي أفضل نقلة هنا", "ارسم ثعلبا", "حل اللغز على الشاشة"],
        "it": ["gioca a scacchi", "disegna un gatto in paint", "gioca a tris", "risolvi questo sudoku"],
        "pt": ["joga xadrez", "desenha um gato no paint", "joga o jogo da velha", "resolve este sudoku"],
        "nl": ["speel schaak", "teken een kat in paint", "speel boter kaas en eieren", "los deze sudoku op"],
    },
}
# More ways of saying the same things: advice and recommendations are answers, closing a dialog is about the
# screen, game moves in words are visual, "how do I … on Windows" is a question, "look it up online" is a task.
MORE = {
    "chat": {
        "en": ["that was fast", "wow nice", "well done", "see ya", "take care", "sleep well", "you're a legend", "much appreciated", "ah ok thanks", "okay cool", "night night", "you're so smart", "good stuff"],
        "fr": ["à plus tard", "à bientôt", "à la prochaine", "dors bien", "prends soin de toi", "t'es un as", "ah ok merci", "d'accord merci", "ok super", "génial", "chapeau", "c'était rapide", "t'es un chef"],
        "de": ["bis bald", "bis dann", "mach's gut", "schlaf gut", "pass auf dich auf", "du bist ein Genie", "ach ok danke", "okay super", "schön dich zu hören", "nett dich zu sehen", "das ging schnell", "stark"],
        "es": ["hasta pronto", "hasta la vista", "cuídate", "que duermas bien", "eres un genio", "eres un máquina", "ah vale gracias", "vale genial", "qué rápido", "muy amable", "un abrazo", "felices sueños"],
        "ar": ["بارك الله فيك", "الله يعطيك العافية", "تسلم", "تسلم إيدك", "ما قصرت", "أنت عبقري", "تمام", "ممتاز", "نوم الهنا", "في أمان الله", "مشكور", "الله يخليك"],
    },
    "answer": {
        "en": ["give me {k} tips for {goal}", "recommend a good {media}", "suggest a {media} for tonight", "write a short {poem} about {nature}", "how do I {winhow} on windows", "how do you {winhow} in windows 11", "is it okay to {social}", "who won the {event}", "who invented the {invention}", "what's the best way to {goal}"],
        "fr": ["donne-moi {k} conseils pour {goal}", "conseille-moi un bon {media}", "propose-moi un {media} pour ce soir", "écris un petit {poem} sur {nature}", "comment on fait pour {winhow} sur windows", "comment {winhow} sous windows 11", "c'est poli de {social}", "qui a gagné {event}", "qui a inventé {invention}", "quelle est la meilleure façon de {goal}", "comment on conjugue {verb}"],
        "de": ["gib mir {k} Tipps für {goal}", "empfiehl mir einen guten {media}", "schlag mir einen {media} für heute Abend vor", "schreib ein kurzes {poem} über {nature}", "wie kann ich unter Windows {winhow}", "wie geht {winhow} in Windows 11", "ist es unhöflich {social}", "wer hat {event} gewonnen", "wer hat {invention} erfunden", "wie konjugiert man {verb}"],
        "es": ["dame {k} consejos para {goal}", "recomiéndame un buen {media}", "sugiéreme una {media} para esta noche", "escribe un {poem} corto sobre {nature}", "cómo se hace para {winhow} en windows", "cómo puedo {winhow} en windows 11", "es de mala educación {social}", "quién ganó {event}", "quién inventó {invention}", "cómo se conjuga {verb}"],
        "ar": ["أعطني {k} نصائح من أجل {goal}", "انصحني بـ{media} جيد", "اقترح علي {media} لهذه الليلة", "اكتب {poem} قصيرة عن {nature}", "كيف أقوم بـ{winhow} في ويندوز", "من فاز بـ{event}", "من اخترع {invention}", "ما أفضل طريقة لـ{goal}"],
    },
    "screen": {
        "en": ["what am I looking at", "what is this on my screen", "who sent the email I have open", "close the dialog", "dismiss this popup", "hit {btn}", "press {btn}", "go further down", "scroll up a bit", "how much does the {thingshown} cost", "what's the total of the {thingshown}", "is this {thingshown} legit"],
        "fr": ["je regarde quoi là", "c'est quoi ça sur mon écran", "qui a envoyé le mail ouvert", "ferme la boîte de dialogue", "fais disparaître cette pop-up", "appuie sur {btn}", "clique sur {btn}", "va plus bas", "remonte un peu", "combien coûte {thingshown}", "quel est le total {thingshown}", "est-ce que {thingshown} est fiable"],
        "de": ["was schaue ich mir gerade an", "was ist das auf meinem Bildschirm", "wer hat die offene Mail geschickt", "schließ das Dialogfeld", "mach das Popup weg", "drück auf {btn}", "klick {btn}", "geh weiter runter", "scroll ein bisschen hoch", "was kostet {thingshown}", "wie hoch ist die Summe {thingshown}", "ist {thingshown} seriös"],
        "es": ["qué estoy mirando", "qué es esto en mi pantalla", "quién mandó el correo abierto", "cierra el cuadro de diálogo", "quita esta ventana emergente", "dale a {btn}", "pulsa {btn}", "sigue bajando", "sube un poco", "cuánto cuesta {thingshown}", "cuál es el total {thingshown}", "es fiable {thingshown}"],
        "ar": ["ماذا أشاهد الآن", "ما هذا الذي على الشاشة", "من أرسل البريد المفتوح", "أغلق مربع الحوار", "أغلق هذه النافذة المنبثقة", "اضغط {btn}", "انزل أكثر قليلا", "اصعد قليلا", "كم سعر {thingshown}", "كم المجموع في {thingshown}"],
    },
    "task": {
        "en": ["check online what the weather is in {city}", "look online for {topic}", "play some {music}", "put on some {music}", "turn the sound down to {pct}", "lower the volume to {pct}", "set the volume to {pct}", "check the news on {site}", "go to {site} and find {topic}"],
        "fr": ["regarde sur internet la météo à {city}", "cherche en ligne {topic}", "mets un peu de {music}", "lance de la {music}", "baisse le son à {pct}", "monte le volume à {pct}", "mets le volume à {pct}", "regarde les infos sur {site}", "va sur {site} et trouve {topic}"],
        "de": ["schau online nach dem Wetter in {city}", "such im Netz nach {topic}", "mach ein bisschen {music} an", "spiel {music}", "mach den Ton auf {pct}", "stell die Lautstärke auf {pct}", "schau die Nachrichten auf {site}", "geh auf {site} und finde {topic}"],
        "es": ["mira en internet el tiempo en {city}", "busca en línea {topic}", "pon un poco de {music}", "pon {music}", "baja el sonido a {pct}", "sube el volumen a {pct}", "mira las noticias en {site}", "entra en {site} y busca {topic}"],
        "ar": ["ابحث في الإنترنت عن الطقس في {city}", "شغل بعض {music}", "اخفض الصوت إلى {pct}", "ارفع الصوت إلى {pct}", "افتح موقع {site} وابحث عن {topic}"],
    },
    "visual": {
        "en": ["{piece} to {sq}", "move my {piece} to {sq}", "let's play a game of {game}", "win this {game} game", "beat me at {game}", "drag the {gamepiece} onto the {spot}", "drop the {gamepiece} in the {spot}", "keep playing until the game is over", "fill the background with {color} in paint", "color the {shape} {color}", "your turn in the game"],
        "fr": ["{piece} en {sq}", "avance mon {piece} en {sq}", "on fait une partie de {game}", "gagne cette partie de {game}", "bats-moi aux {game}", "glisse {gamepiece} sur {spot}", "dépose {gamepiece} dans {spot}", "continue la partie jusqu'au bout", "remplis le fond en {color} dans paint", "colorie {shape} en {color}", "à toi de jouer dans le jeu"],
        "de": ["{piece} nach {sq}", "zieh meinen {piece} auf {sq}", "lass uns eine Runde {game} spielen", "gewinn diese {game} Runde", "schlag mich in {game}", "zieh {gamepiece} auf {spot}", "leg {gamepiece} auf {spot}", "spiel weiter bis zum Ende", "füll den Hintergrund {color} in Paint", "mal {shape} {color} an", "du bist dran im Spiel"],
        "es": ["{piece} a {sq}", "mueve mi {piece} a {sq}", "echamos una partida de {game}", "gana esta partida de {game}", "gáname al {game}", "arrastra {gamepiece} a {spot}", "suelta {gamepiece} en {spot}", "sigue jugando hasta el final", "rellena el fondo de {color} en paint", "pinta {shape} de {color}", "te toca en el juego"],
        "ar": ["حرك {piece} إلى {sq}", "هيا نلعب {game}", "اربح هذه الجولة من {game}", "اسحب {gamepiece} إلى {spot}", "استمر في اللعب حتى النهاية", "لون الخلفية باللون {color} في الرسام"],
    },
}
SLOTS = {
    "k": {"en": ["three", "five", "a few"], "fr": ["trois", "cinq", "quelques"], "de": ["drei", "fünf", "ein paar"], "es": ["tres", "cinco", "unos"], "ar": ["ثلاث", "خمس"]},
    "goal": {"en": ["sleeping better", "learning faster", "saving money", "staying focused"], "fr": ["mieux dormir", "apprendre plus vite", "économiser", "rester concentré"], "de": ["besseren Schlaf", "schneller lernen", "Geld sparen", "Konzentration"], "es": ["dormir mejor", "aprender más rápido", "ahorrar dinero", "concentrarme"], "ar": ["النوم الجيد", "التعلم بسرعة", "توفير المال"]},
    "media": {"en": ["book", "movie", "series", "podcast", "album"], "fr": ["livre", "film", "série", "podcast"], "de": ["Buch", "Film", "Podcast", "Roman"], "es": ["libro", "película", "serie", "podcast"], "ar": ["كتاب", "فيلم", "مسلسل"]},
    "poem": {"en": ["poem", "haiku", "song", "story"], "fr": ["poème", "haïku", "conte", "texte"], "de": ["Gedicht", "Haiku", "Lied", "Märchen"], "es": ["poema", "haiku", "cuento", "verso"], "ar": ["قصيدة", "قصة"]},
    "nature": {"en": ["the sea", "autumn", "the night", "snow"], "fr": ["la mer", "l'hiver", "la nuit", "la neige"], "de": ["das Meer", "den Herbst", "die Nacht", "Schnee"], "es": ["el mar", "el otoño", "la noche", "la nieve"], "ar": ["البحر", "الخريف", "الليل"]},
    "winhow": {"en": ["take a screenshot", "change the wallpaper", "find my ip address", "update drivers", "split the screen"], "fr": ["faire une capture d'écran", "changer le fond d'écran", "trouver mon adresse ip", "partager l'écran en deux"], "de": ["einen Screenshot machen", "das Hintergrundbild ändern", "meine IP finden", "den Bildschirm teilen"], "es": ["hacer una captura de pantalla", "cambiar el fondo", "encontrar mi ip", "dividir la pantalla"], "ar": ["أخذ لقطة شاشة", "تغيير الخلفية", "معرفة عنوان ip"]},
    "social": {"en": ["text during dinner", "be late to a party", "tip in Japan"], "fr": ["envoyer des textos à table", "arriver en retard", "laisser un pourboire au Japon"], "de": ["beim Essen zu schreiben", "zu spät zu kommen", "in Japan Trinkgeld zu geben"], "es": ["escribir mensajes en la cena", "llegar tarde", "dar propina en Japón"], "ar": ["التأخر عن موعد"]},
    "event": {"en": ["the world cup in 2014", "the last super bowl", "the 2020 election"], "fr": ["la coupe du monde 2014", "le dernier tour de France", "l'euro 2016"], "de": ["die WM 2014", "die letzte Tour de France", "die EM 2016"], "es": ["el mundial de 2014", "el último tour de Francia", "la eurocopa 2016"], "ar": ["كأس العالم 2014", "آخر بطولة"]},
    "invention": {"en": ["light bulb", "printing press", "internet", "radio"], "fr": ["l'ampoule", "le téléphone", "internet", "la radio"], "de": ["die Glühbirne", "den Buchdruck", "das Internet", "das Radio"], "es": ["la imprenta", "el teléfono", "internet", "la radio"], "ar": ["الهاتف", "الطباعة", "الراديو"]},
    "verb": {"fr": ["être au passé simple", "faire au subjonctif"], "de": ["sein im Präteritum", "gehen im Perfekt"], "es": ["ir en pretérito", "ser en subjuntivo"], "en": ["to be"], "ar": ["كتب"]},
    "btn": {"en": ["submit", "send", "next", "continue", "OK", "cancel"], "fr": ["envoyer", "valider", "suivant", "continuer", "annuler"], "de": ["senden", "weiter", "bestätigen", "abbrechen"], "es": ["enviar", "siguiente", "continuar", "cancelar"], "ar": ["إرسال", "التالي", "متابعة"]},
    "thingshown": {"en": ["cart", "this item", "this offer", "this site"], "fr": ["ce panier", "cet article", "cette offre", "ce site"], "de": ["der Warenkorb", "dieser Artikel", "dieses Angebot", "diese Seite"], "es": ["el carrito", "este artículo", "esta oferta", "esta web"], "ar": ["السلة", "هذا المنتج", "هذا العرض"]},
    "city": {"en": ["London", "Paris", "Berlin", "Madrid"], "fr": ["Lyon", "Marseille", "Paris"], "de": ["Hamburg", "München", "Berlin"], "es": ["Sevilla", "Madrid", "Barcelona"], "ar": ["القاهرة", "دبي", "الرياض"]},
    "music": {"en": ["jazz", "lofi", "chill music", "rock"], "fr": ["jazz", "musique", "musique calme", "rock"], "de": ["Jazz", "Musik", "ruhige Musik", "Rock"], "es": ["jazz", "música", "música tranquila", "rock"], "ar": ["موسيقى", "موسيقى هادئة", "جاز"]},
    "pct": {"en": ["20", "50 percent", "max"], "fr": ["20", "50 pour cent", "fond"], "de": ["20", "50 Prozent", "maximal"], "es": ["20", "50 por ciento", "tope"], "ar": ["عشرين", "خمسين بالمئة"]},
    "site": {"en": ["bbc.com", "reddit", "wikipedia"], "fr": ["lemonde.fr", "wikipédia", "reddit"], "de": ["spiegel.de", "wikipedia", "reddit"], "es": ["elpais.com", "wikipedia", "reddit"], "ar": ["الجزيرة", "ويكيبيديا"]},
    "piece": {"en": ["knight", "bishop", "queen", "rook", "pawn"], "fr": ["cavalier", "fou", "dame", "tour", "pion"], "de": ["Springer", "Läufer", "Dame", "Turm", "Bauer"], "es": ["caballo", "alfil", "dama", "torre", "peón"], "ar": ["الحصان", "الفيل", "الملكة", "القلعة"]},
    "sq": {"en": ["e5", "d4", "g6", "b3", "h7"], "fr": ["e5", "d4", "g6", "b3"], "de": ["e5", "d4", "g6", "b3"], "es": ["e5", "d4", "g6", "b3"], "ar": ["e5", "d4", "g6"]},
    "game": {"en": ["chess", "checkers", "tic tac toe", "connect four", "solitaire"], "fr": ["échecs", "dames", "morpion", "puissance 4", "solitaire"], "de": ["Schach", "Dame", "Tic Tac Toe", "Vier gewinnt", "Solitär"], "es": ["ajedrez", "damas", "tres en raya", "conecta cuatro", "solitario"], "ar": ["الشطرنج", "الداما", "إكس أو"]},
    "gamepiece": {"en": ["piece", "card", "tile", "block"], "fr": ["la pièce", "la carte", "la tuile", "le jeton"], "de": ["die Figur", "die Karte", "den Stein", "den Block"], "es": ["la ficha", "la carta", "la pieza", "el bloque"], "ar": ["القطعة", "البطاقة"]},
    "spot": {"en": ["empty square", "free slot", "top row", "pile"], "fr": ["la case vide", "la pile", "la ligne du haut"], "de": ["das leere Feld", "den Stapel", "die obere Reihe"], "es": ["la casilla vacía", "el montón", "la fila de arriba"], "ar": ["المربع الفارغ", "الكومة"]},
    "color": {"en": ["green", "red", "blue"], "fr": ["vert", "rouge", "bleu"], "de": ["grün", "rot", "blau"], "es": ["verde", "rojo", "azul"], "ar": ["الأخضر", "الأحمر"]},
    "shape": {"en": ["square", "circle", "sky"], "fr": ["le carré", "le cercle", "le ciel"], "de": ["das Quadrat", "den Kreis", "den Himmel"], "es": ["el cuadrado", "el círculo", "el cielo"], "ar": ["المربع"]},
}
COUNTRIES = {"en": ["Japan", "Canada", "Brazil", "Egypt"], "fr": ["l'Espagne", "le Japon", "l'Italie", "l'Égypte"], "de": ["Frankreich", "Japan", "Spanien", "Kanada"], "es": ["Francia", "Japón", "Italia", "Canadá"], "ar": ["فرنسا", "اليابان", "مصر", "كندا"], "it": ["Francia", "Spagna"], "pt": ["França", "Espanha"], "nl": ["Frankrijk", "Spanje"]}
TXT = {"en": ["hello world", "buy milk", "meeting at 5", "I love foxes"], "fr": ["bonjour le monde", "acheter du lait", "réunion à 17h", "j'aime les renards"], "de": ["hallo welt", "Milch kaufen", "Treffen um 5", "ich mag Füchse"], "es": ["hola mundo", "comprar leche", "reunión a las 5", "me gustan los zorros"], "ar": ["مرحبا بالعالم", "شراء الحليب", "اجتماع في الخامسة"], "it": ["ciao mondo"], "pt": ["olá mundo"], "nl": ["hallo wereld"]}
WORDS = ["projets", "budget", "photos", "rapport", "notes", "test"]
PREFIX = {
    "en": ["", "", "", "please ", "can you ", "could you ", "hey foxy ", "foxy ", "i want you to ", "quickly "],
    "fr": ["", "", "", "s'il te plaît ", "tu peux ", "peux-tu ", "foxy ", "salut foxy ", "je veux que tu "],
    "de": ["", "", "", "bitte ", "kannst du ", "foxy ", "hey foxy ", "könntest du "],
    "es": ["", "", "", "por favor ", "puedes ", "foxy ", "oye foxy ", "podrías "],
    "ar": ["", "", "", "من فضلك ", "هل يمكنك ", "فوكسي "],
    "it": ["", "per favore ", "puoi "], "pt": ["", "por favor ", "podes "], "nl": ["", "alsjeblieft ", "kun je "],
}
SUFFIX = ["", "", "", "", "?", "!", ".", " please", " thanks"]
SUFFIX_L = {"en": SUFFIX, "fr": ["", "", "", "?", "!", ".", " stp", " merci"], "de": ["", "", "", "?", "!", ".", " bitte", " danke"], "es": ["", "", "", "?", "!", ".", " por favor", " gracias"], "ar": ["", "", "؟", "!", "."], "it": ["", "?", "."], "pt": ["", "?", "."], "nl": ["", "?", "."]}


def fill(t, lang):
    d = lambda k: R.choice(k.get(lang) or k["en"])
    for name, by_lang in SLOTS.items():
        while "{" + name + "}" in t:
            t = t.replace("{" + name + "}", d(by_lang), 1)
    return (t.replace("{app}", d(APPS)).replace("{thing}", d(THINGS)).replace("{topic}", d(TOPICS))
            .replace("{country}", d(COUNTRIES)).replace("{txt}", d(TXT)).replace("{word}", R.choice(WORDS))
            .replace("{n}", str(R.randint(2, 99))).replace("{m}", str(R.randint(2, 99))))


def variants(route, lang, t, k):
    out = set()
    for _ in range(k * 3):
        s = fill(t, lang)
        if route == "chat":
            s = s + R.choice(NAMES)
        elif R.random() < 0.6:
            s = R.choice(PREFIX[lang]) + s
        s = s + R.choice(SUFFIX_L[lang])
        if R.random() < 0.5:
            s = s[0].upper() + s[1:]
        out.add(s.strip())
        if len(out) >= k:
            break
    return out


def norm(text):
    """Lowercase letters, digits and single spaces, without Foxy's name (as the Rust side compares)."""
    words = re.split(r"[^\w]+", text.lower())
    return " ".join(w for w in words if w and w not in ("foxy", "fox", "foxie", "فوكسي"))


def main():
    rows = set()
    for route, by_lang in MORE.items():
        for lang, templates in by_lang.items():
            T[route].setdefault(lang, []).extend(templates)
    for route, by_lang in T.items():
        for lang, templates in by_lang.items():
            k = 12 if route == "chat" else 6
            for t in templates:
                for s in variants(route, lang, t, k):
                    rows.add((route, lang, s))
    # A greeting in front of a request does not make it small talk.
    for lang in ["en", "fr", "de", "es", "ar"]:
        for route in ["task", "screen", "answer", "visual"]:
            for t in R.sample(T[route][lang], min(8, len(T[route][lang]))):
                hello = R.choice(T["chat"][lang][:6])
                rows.add((route, lang, f"{hello} {fill(t, lang)}"))
    # The evaluation sets stay unseen: a generated line that matches one of theirs (case, punctuation and Foxy's
    # name aside) is left out.
    data = Path(__file__).resolve().parent.parent / "crates" / "foxy-brain" / "data"
    held_out = set()
    for name in ["router_eval.tsv", "router_blind.tsv"]:
        if (data / name).exists():
            held_out |= {norm(l.split("\t")[2]) for l in (data / name).read_text(encoding="utf-8").splitlines() if l.count("\t") >= 2}
    out = sorted(r for r in rows if norm(r[2]) not in held_out)
    R.shuffle(out)
    path = data / "router_train.tsv"
    path.write_text("".join(f"{r}\t{l}\t{s}\n" for r, l, s in out), encoding="utf-8")
    print(f"{len(out)} examples -> {path}")


if __name__ == "__main__":
    main()
