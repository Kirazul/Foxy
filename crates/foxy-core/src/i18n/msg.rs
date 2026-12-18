//! The message ids. Shared by the library and `build.rs` (which packs the tables), so keep it plain Rust with no
//! dependencies. Adding a message: add its id here (any place) and its English text in `en.rs`; other languages
//! fall back to English until they have it.

macro_rules! messages {
    ($($id:ident),* $(,)?) => {
        /// A user-facing string. Look it up with [`crate::i18n::t`] (or [`crate::i18n::tf`] for `{placeholders}`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum Msg {
            $($id),*
        }

        impl Msg {
            /// Every message, in id order.
            pub const ALL: &'static [Msg] = &[$(Msg::$id),*];
        }
    };
}

/// How many messages there are.
pub const COUNT: usize = Msg::ALL.len();

messages! {
    Settings, Cancel, Save, Stop, Retry, Back, Continue, Done, Change, Show, Hide, Model, Checking, Listening,
    Transcribing, Hold, Tap, DoubleTap, ChatCue, UntilClick, UntilRelease, UntilTap, ChatWorking, ChatReady,
    ChatEmpty, Suggest1, Suggest2, Suggest3, Suggest4, Copy, CopyMessage, CopyAll, CopyLink, Copied, NewMessages,
    OneMoment, CardTitle, Allow, Deny, CardHint, TrayClick,
    TrayTip, TrayVoice, TrayOpen, TraySettings, TrayQuit, HotkeyInvalid, HotkeyIsFoxys, HotkeyIsVoice, HotkeyTaken,
    HotkeyClashMain, HotkeyClashVoice, HotkeyNeedsModifier, HotkeyNeedsKey, HotkeyUnusable, HotkeyPress,
    HotkeyClickToSet, AppliesOnSave, SettingsTitle, TabVoice, TabGeneral, TestConnection, ChooseBrain,
    ThinkingEffort, EffortLow, EffortMedium, EffortHigh, OfflineVoice, EngineReady, EngineNotDownloaded,
    EngineDownloading, VoiceAbout, VoicePrivate, VoiceShortcut, HoldToTalk, TapToTalk, FoxysHotkey, HoldingTalks,
    WakeWord, WakeWordWhy, FoxSize, SizeSmall, SizeMedium, SizeLarge, Theme, ThemeSystem, ThemeDark, ThemeLight,
    Hotkey, HotkeyGestures, FullAccess, FullAccessWhy, SharedCursor, SharedCursorWhy, Language, LanguageAuto,
    GroupRecommended, GroupMore, GroupLocal, GroupCustom, HintBrowser, HintKey, HintLocal, HintCustom,
    CustomEndpoint, StyleAuto, KeyHintMistral, InUse, Running, NotRunning, KeySaved, Recommended, SubBrowser, SubKey,
    SubLocal, SubCustom, SignInWith, WaitingBrowser, SignInWhy, OrPasteKey, GetKey, ApiKey, EndpointUrl, ApiStyle,
    GetApp, LocalRunning, LocalNotRunning, LocalLooking, KeyCueSaved, KeyCueOptional, KeyCue, KeyCueHint, ModelCue,
    NeedHttps, NeedSignIn, NeedKey, NeedKeyForModels, SignedIn, CantOpenBrowserAt, KeyFromClipboard,
    ClipboardStopped, BrowserNoAnswer, CopyKeyNow, KeyIsSaved, KeyStays, NoModelsYet, NoModelMatch, ConnectedNoList,
    ConnectedOne, ConnectedMany, NothingAnswering, ConnRefused, ConnTimeout, ConnNoHost, ConnTls, HttpKeyRefused,
    HttpNoCredit, HttpNoList, HttpRateLimited, HttpTrouble, ListNotJson, ListUnexpected, NeedKeyFirst, SignInNoCode,
    SignInNotOffered, SignInCantListen, CantOpenBrowser, SignInCancelled, SignInTimeout, SignInUnfinished,
    SignInRefused, SignInNoKey, PageWrongTitle, PageWrongText, PageCancelledText, PageDoneTitle, PageDoneText,
    WelcomeTitle, HiImFoxy, Intro, CallYou, FirstNameCue, ConnectBrain, NiceToMeet, ThinkWith, KeyStaysHere,
    SkipForNow, AllSet, AllSetName, ClickTrayFox, TapKey, QuickBar, FullChat, TalkLetGo, HoldOrTap, SettingsWhere,
    AddKeyLater, AlreadyRunning, Hi, HiName, GesturesNoKey, Gestures, GesturesVoice, NoModelYet, NeedModel,
    AddKeyWhenReady, SaveFailed, SettingsSaved, SavedThinkWith, SavedNeedKey, NewConversation, MayI, AllowAction,
    Allowed, Denied, GoingOn, SayContinue, StepsOne, StepsMany, CantReadScreen, NoMic, NoMicNote, HeardNothing,
    DidntCatch, RecordingFailed, SpeechFailed, VoiceNotReady, VoiceDownload, VoiceGetting, VoiceGettingPct,
    VoiceReady, VoiceFailed, WakeDownload, WakeFailed, Stopped, StoppedTakeover, NoResult, TooManySteps,
    ScreenUnreadable, CheckingResult, WaitWhileTalking, MouseBusy, ReleaseKey, FullAccessStep, SwitchingTo, ReadingWindow,
    WaitingFor, Waiting, ErrKey, ErrNotFound, ErrCredit, ErrRateLimit, ErrRefused, ErrProvider, ErrOffline, ErrCall,
    StatusThinking, StatusAsking, StatusReasoning, StatusWriting, StatusLooking, StatusYourOk, StatusYourAnswer, StatusRetrying, StatusStalled, Stuck, ResumedAfterPause,
    StateIdle,
    StateThinking,
    StateActing,
    StateWaiting,
    StatePaused,
    StateDone,
    StateError,
    StepStatus,
    NewChat,
    Edit,
    ModeAsk,
    ModeAskWhy,
    ModeBackground,
    ModeBackgroundWhy,
    ModeDrive,
    ModeDriveWhy,
    ModeGuide,
    ModeGuideWhy,
    CopyCode,
    AgreeSave,
    DataSentTo,
    DataStaysHere,
    Download,
    LanguagesMany,
    OllamaGet,
    OllamaModels,
    OllamaNone,
    OllamaPulling,
    Sounds,
    SoundsWhy,
    SpeakReplies,
    SpeakRepliesWhy,
    SpeedFast,
    SpeedFastest,
    SpeedSlower,
    UseModel,
    Volume,
    WakeCommon,
    WakeCustom,
    WakeEmpty,
    WakeLetters,
    WakePhrase,
    WakeSensitivity,
    WakeSensitivityWhy,
    WakeTooLong,
    WakeTooShort,
    DemoIntro,
    DemoAsk,
    DemoStep1,
    DemoStep2,
    DemoStep3,
    DemoDone,
    SeeItWork,
    RelaunchVoice,
    RelaunchKey,
    RelaunchClick,
    OpenChat,
    FoxTalk,
    FoxHideHour,
}
