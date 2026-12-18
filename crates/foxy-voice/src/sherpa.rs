//! A minimal binding to the sherpa-onnx C API (the offline recognizer and the keyword spotter), loaded at run time
//! from Foxy's voice folder so foxy.exe itself links nothing heavy and starts fine without it.
//!
//! The structs mirror `sherpa-onnx/c-api/c-api.h` of [`VERSION`] field for field. The library's version is
//! checked before use, because a different version may lay the config out differently.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

/// The sherpa-onnx release these declarations match.
pub(crate) const VERSION: &str = "2.0.4";
/// The C API library and the ONNX Runtime it depends on, both in the voice folder.
pub(crate) const C_API_DLL: &str = "sherpa-onnx-c-api.dll";
pub(crate) const ONNXRUNTIME_DLL: &str = "onnxruntime.dll";

type Ptr = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct FeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TransducerConfig {
    encoder: Ptr,
    decoder: Ptr,
    joiner: Ptr,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WhisperConfig {
    encoder: Ptr,
    decoder: Ptr,
    language: Ptr,
    task: Ptr,
    tail_paddings: i32,
    enable_token_timestamps: i32,
    enable_segment_timestamps: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SenseVoiceConfig {
    model: Ptr,
    language: Ptr,
    use_itn: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CanaryConfig {
    encoder: Ptr,
    decoder: Ptr,
    src_lang: Ptr,
    tgt_lang: Ptr,
    use_pnc: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FunAsrNanoConfig {
    encoder_adaptor: Ptr,
    llm: Ptr,
    embedding: Ptr,
    tokenizer: Ptr,
    system_prompt: Ptr,
    user_prompt: Ptr,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    language: Ptr,
    itn: i32,
    hotwords: Ptr,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Qwen3AsrConfig {
    conv_frontend: Ptr,
    encoder: Ptr,
    decoder: Ptr,
    tokenizer: Ptr,
    max_total_len: i32,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    hotwords: Ptr,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CohereTranscribeConfig {
    encoder: Ptr,
    decoder: Ptr,
    language: Ptr,
    use_punct: i32,
    use_itn: i32,
}

/// `SherpaOnnxOfflineModelConfig`. Sub-configs Foxy never fills are spelled as their pointer fields.
#[repr(C)]
#[derive(Clone, Copy)]
struct ModelConfig {
    transducer: TransducerConfig,
    paraformer: [Ptr; 1],
    nemo_ctc: [Ptr; 1],
    whisper: WhisperConfig,
    tdnn: [Ptr; 1],
    tokens: Ptr,
    num_threads: i32,
    debug: i32,
    provider: Ptr,
    model_type: Ptr,
    modeling_unit: Ptr,
    bpe_vocab: Ptr,
    telespeech_ctc: Ptr,
    sense_voice: SenseVoiceConfig,
    moonshine: [Ptr; 5],
    fire_red_asr: [Ptr; 2],
    dolphin: [Ptr; 1],
    zipformer_ctc: [Ptr; 1],
    canary: CanaryConfig,
    wenet_ctc: [Ptr; 1],
    omnilingual: [Ptr; 1],
    medasr: [Ptr; 1],
    funasr_nano: FunAsrNanoConfig,
    fire_red_asr_ctc: [Ptr; 1],
    qwen3_asr: Qwen3AsrConfig,
    cohere_transcribe: CohereTranscribeConfig,
    w2v_bert_ctc: [Ptr; 1],
    kaldi: [Ptr; 1],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LmConfig {
    model: Ptr,
    scale: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CtcFstDecoderConfig {
    graph: Ptr,
    max_active: i32,
}

/// `SherpaOnnxOfflineRecognizerConfig`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RecognizerConfig {
    feat_config: FeatureConfig,
    model_config: ModelConfig,
    lm_config: LmConfig,
    decoding_method: Ptr,
    max_active_paths: i32,
    hotwords_file: Ptr,
    hotwords_score: f32,
    rule_fsts: Ptr,
    rule_fars: Ptr,
    blank_penalty: f32,
    hr: [Ptr; 3],
    ctc_fst_decoder_config: CtcFstDecoderConfig,
}

/// The config with zeroed bytes after it, so even a library that reads a field or two past the end of the struct
/// (a newer layout) sees "unset" rather than garbage. Zero means "default" everywhere in the C API.
#[repr(C)]
struct PaddedConfig {
    config: RecognizerConfig,
    _tail: [u64; 64],
}

/// `SherpaOnnxOnlineModelConfig` (streaming models: the keyword spotter's zipformer transducer).
#[repr(C)]
#[derive(Clone, Copy)]
struct OnlineModelConfig {
    transducer: TransducerConfig,
    paraformer: [Ptr; 2],
    zipformer2_ctc: [Ptr; 1],
    tokens: Ptr,
    num_threads: i32,
    provider: Ptr,
    debug: i32,
    model_type: Ptr,
    modeling_unit: Ptr,
    bpe_vocab: Ptr,
    tokens_buf: Ptr,
    tokens_buf_size: i32,
    nemo_ctc: [Ptr; 1],
    t_one_ctc: [Ptr; 1],
    kaldi: [Ptr; 1],
}

/// `SherpaOnnxKeywordSpotterConfig`.
#[repr(C)]
#[derive(Clone, Copy)]
struct KwsConfig {
    feat_config: FeatureConfig,
    model_config: OnlineModelConfig,
    max_active_paths: i32,
    num_trailing_blanks: i32,
    keywords_score: f32,
    keywords_threshold: f32,
    keywords_file: Ptr,
    keywords_buf: Ptr,
    keywords_buf_size: i32,
}

/// See [`PaddedConfig`].
#[repr(C)]
struct PaddedKwsConfig {
    config: KwsConfig,
    _tail: [u64; 64],
}

/// The first field of `SherpaOnnxKeywordResult` (empty when nothing was spotted); the rest is never read.
#[repr(C)]
pub(crate) struct KeywordHead {
    keyword: *const c_char,
}

type GetVersionStr = unsafe extern "C" fn() -> *const c_char;
type CreateKws = unsafe extern "C" fn(*const KwsConfig) -> *const c_void;
type KwsStreamFn = unsafe extern "C" fn(*const c_void, *const c_void);
type KwsReady = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;
type GetKeyword = unsafe extern "C" fn(*const c_void, *const c_void) -> *const KeywordHead;
type DestroyKeyword = unsafe extern "C" fn(*const KeywordHead);
type OnlineAccept = unsafe extern "C" fn(*const c_void, i32, *const f32, i32);
type CreateRecognizer = unsafe extern "C" fn(*const RecognizerConfig) -> *const c_void;
type DestroyRecognizer = unsafe extern "C" fn(*const c_void);
type CreateStream = unsafe extern "C" fn(*const c_void) -> *const c_void;
type DestroyStream = unsafe extern "C" fn(*const c_void);
type AcceptWaveform = unsafe extern "C" fn(*const c_void, i32, *const f32, i32);
type Decode = unsafe extern "C" fn(*const c_void, *const c_void);
type GetResult = unsafe extern "C" fn(*const c_void) -> *const ResultHead;
type DestroyResult = unsafe extern "C" fn(*const ResultHead);

/// The first field of `SherpaOnnxOfflineRecognizerResult`; the rest is never read.
#[repr(C)]
pub(crate) struct ResultHead {
    text: *const c_char,
}

/// The loaded library's entry points. Loaded once and never unloaded (ONNX Runtime does not like being unloaded).
pub(crate) struct Api {
    create_recognizer: CreateRecognizer,
    destroy_recognizer: DestroyRecognizer,
    create_stream: CreateStream,
    destroy_stream: DestroyStream,
    accept_waveform: AcceptWaveform,
    decode: Decode,
    get_result: GetResult,
    destroy_result: DestroyResult,
    create_kws: CreateKws,
    destroy_kws: DestroyRecognizer,
    create_kws_stream: CreateStream,
    destroy_online_stream: DestroyStream,
    online_accept: OnlineAccept,
    kws_ready: KwsReady,
    kws_decode: KwsStreamFn,
    kws_reset: KwsStreamFn,
    get_keyword: GetKeyword,
    destroy_keyword: DestroyKeyword,
}

fn load_dll(path: &Path) -> Result<HMODULE> {
    // Dependencies resolve from the DLL's own folder first, then System32: never the current directory or PATH.
    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
    // SAFETY: the path is a valid wide string for the call; no file handle is passed.
    unsafe { LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, flags) }
        .with_context(|| format!("loading {}", path.display()))
}

/// Look up `name` in `module` as a function pointer of type `F`.
///
/// # Safety
/// `F` must be the exact `extern "C"` signature of the exported function.
unsafe fn symbol<F: Copy>(module: HMODULE, name: &CStr) -> Result<F> {
    // SAFETY: the module is loaded and the name is null-terminated.
    let f = unsafe { GetProcAddress(module, PCSTR(name.as_ptr().cast())) }
        .ok_or_else(|| anyhow!("{C_API_DLL} has no {}", name.to_string_lossy()))?;
    debug_assert_eq!(size_of::<F>(), size_of_val(&f));
    // SAFETY: the caller guarantees `F` is the function's signature; both are plain function pointers.
    Ok(unsafe { std::mem::transmute_copy::<_, F>(&f) })
}

impl Api {
    /// Load the C API from `dir` (ONNX Runtime first, by full path, so a different onnxruntime.dll that Windows
    /// ships in System32 is never picked up), and check its version.
    pub(crate) fn load(dir: &Path) -> Result<Api> {
        load_dll(&dir.join(ONNXRUNTIME_DLL))?;
        let m = load_dll(&dir.join(C_API_DLL))?;
        // SAFETY: every signature below is copied from c-api.h of VERSION, which is checked right after.
        unsafe {
            let version: GetVersionStr = symbol(m, c"SherpaOnnxGetVersionStr")?;
            let found = CStr::from_ptr(version()).to_string_lossy().into_owned();
            if found != VERSION {
                bail!("{C_API_DLL} is version {found}, Foxy needs {VERSION}");
            }
            Ok(Api {
                create_recognizer: symbol(m, c"SherpaOnnxCreateOfflineRecognizer")?,
                destroy_recognizer: symbol(m, c"SherpaOnnxDestroyOfflineRecognizer")?,
                create_stream: symbol(m, c"SherpaOnnxCreateOfflineStream")?,
                destroy_stream: symbol(m, c"SherpaOnnxDestroyOfflineStream")?,
                accept_waveform: symbol(m, c"SherpaOnnxAcceptWaveformOffline")?,
                decode: symbol(m, c"SherpaOnnxDecodeOfflineStream")?,
                get_result: symbol(m, c"SherpaOnnxGetOfflineStreamResult")?,
                destroy_result: symbol(m, c"SherpaOnnxDestroyOfflineRecognizerResult")?,
                create_kws: symbol(m, c"SherpaOnnxCreateKeywordSpotter")?,
                destroy_kws: symbol(m, c"SherpaOnnxDestroyKeywordSpotter")?,
                create_kws_stream: symbol(m, c"SherpaOnnxCreateKeywordStream")?,
                destroy_online_stream: symbol(m, c"SherpaOnnxDestroyOnlineStream")?,
                online_accept: symbol(m, c"SherpaOnnxOnlineStreamAcceptWaveform")?,
                kws_ready: symbol(m, c"SherpaOnnxIsKeywordStreamReady")?,
                kws_decode: symbol(m, c"SherpaOnnxDecodeKeywordStream")?,
                kws_reset: symbol(m, c"SherpaOnnxResetKeywordStream")?,
                get_keyword: symbol(m, c"SherpaOnnxGetKeywordResult")?,
                destroy_keyword: symbol(m, c"SherpaOnnxDestroyKeywordResult")?,
            })
        }
    }
}

/// The model files of a NeMo transducer (encoder, decoder, joiner and tokens).
pub(crate) struct TransducerFiles<'a> {
    pub encoder: &'a Path,
    pub decoder: &'a Path,
    pub joiner: &'a Path,
    pub tokens: &'a Path,
}

/// A loaded offline recognizer. Not thread-safe by itself: keep it behind a mutex.
pub(crate) struct Recognizer {
    api: &'static Api,
    ptr: *const c_void,
}

// SAFETY: the recognizer is a heap object with no thread affinity; the owner serialises access with a mutex.
unsafe impl Send for Recognizer {}

fn c_path(p: &Path) -> Result<CString> {
    let s = crate::local::native_path(p);
    CString::new(s).map_err(|_| anyhow!("path has a NUL byte: {}", p.display()))
}

/// The files of a Moonshine v2 model (encoder, merged decoder and tokens).
pub(crate) struct MoonshineFiles<'a> {
    pub encoder: &'a Path,
    pub merged_decoder: &'a Path,
    pub tokens: &'a Path,
}

/// An offline model's files, by architecture.
pub(crate) enum ModelFiles<'a> {
    Transducer(TransducerFiles<'a>),
    Moonshine(MoonshineFiles<'a>),
}

impl Recognizer {
    pub(crate) fn new(api: &'static Api, files: &ModelFiles, threads: i32) -> Result<Recognizer> {
        // Every path the config points to, kept alive until the call returns.
        let paths: Vec<&Path> = match files {
            ModelFiles::Transducer(f) => vec![f.encoder, f.decoder, f.joiner, f.tokens],
            ModelFiles::Moonshine(f) => vec![f.encoder, f.merged_decoder, f.tokens],
        };
        let c_paths = paths.into_iter().map(c_path).collect::<Result<Vec<CString>>>()?;
        // SAFETY: an all-zero config is the documented starting point (null pointers and zeros mean "default").
        let mut padded: PaddedConfig = unsafe { std::mem::zeroed() };
        let c = &mut padded.config;
        c.feat_config = FeatureConfig { sample_rate: crate::SAMPLE_RATE as i32, feature_dim: 80 };
        match files {
            ModelFiles::Transducer(_) => {
                let [encoder, decoder, joiner, tokens] = [&c_paths[0], &c_paths[1], &c_paths[2], &c_paths[3]];
                c.model_config.transducer =
                    TransducerConfig { encoder: encoder.as_ptr(), decoder: decoder.as_ptr(), joiner: joiner.as_ptr() };
                c.model_config.tokens = tokens.as_ptr();
            }
            ModelFiles::Moonshine(_) => {
                // preprocessor, encoder, uncached_decoder, cached_decoder, merged_decoder (v2 models need only
                // the encoder and the merged decoder).
                c.model_config.moonshine[1] = c_paths[0].as_ptr();
                c.model_config.moonshine[4] = c_paths[1].as_ptr();
                c.model_config.tokens = c_paths[2].as_ptr();
            }
        }
        c.model_config.num_threads = threads;
        c.model_config.provider = c"cpu".as_ptr();
        c.decoding_method = c"greedy_search".as_ptr();
        // SAFETY: the config and every string it points to live until the call returns; the library copies them.
        let ptr = unsafe { (api.create_recognizer)(&padded.config) };
        if ptr.is_null() {
            bail!("the offline speech model could not be loaded (damaged files? delete the voice folder to fetch it again)");
        }
        Ok(Recognizer { api, ptr })
    }

    /// Transcribe mono samples in -1..1 at `rate` Hz (resampled to 16 kHz by the library if needed).
    pub(crate) fn transcribe(&mut self, samples: &[f32], rate: u32) -> Result<String> {
        let rate = i32::try_from(rate).map_err(|_| anyhow!("bad sample rate {rate}"))?;
        let n = i32::try_from(samples.len()).map_err(|_| anyhow!("take too long"))?;
        // SAFETY: the recognizer is alive; the stream and result are destroyed before returning, and `samples`
        // outlives the call that reads it.
        unsafe {
            let stream = (self.api.create_stream)(self.ptr);
            if stream.is_null() {
                bail!("could not start an offline speech stream");
            }
            (self.api.accept_waveform)(stream, rate, samples.as_ptr(), n);
            (self.api.decode)(self.ptr, stream);
            let result = (self.api.get_result)(stream);
            let text = if result.is_null() || (*result).text.is_null() {
                String::new()
            } else {
                CStr::from_ptr((*result).text).to_string_lossy().into_owned()
            };
            if !result.is_null() {
                (self.api.destroy_result)(result);
            }
            (self.api.destroy_stream)(stream);
            Ok(text.trim().to_string())
        }
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        // SAFETY: created by create_recognizer and destroyed exactly once.
        unsafe { (self.api.destroy_recognizer)(self.ptr) }
    }
}

/// How eager the spotter is. `threshold`: the probability a keyword needs (higher = fewer false alarms);
/// `score`: the boost its tokens get during the search (higher = easier to spot).
#[derive(Clone, Copy, Debug)]
pub(crate) struct KwsTuning {
    pub threshold: f32,
    pub score: f32,
    pub trailing_blanks: i32,
}

/// A loaded keyword spotter with its one stream (the microphone). Not thread-safe: one listener thread owns it.
pub(crate) struct Spotter {
    api: &'static Api,
    ptr: *const c_void,
    stream: *const c_void,
}

// SAFETY: heap objects with no thread affinity, used by one thread at a time (the owner moves it to its thread).
unsafe impl Send for Spotter {}

impl Spotter {
    /// Load the zipformer transducer in `files` and listen for `keywords` (lines of `tokens @Name`).
    pub(crate) fn new(api: &'static Api, files: &TransducerFiles, keywords: &str, tuning: KwsTuning) -> Result<Spotter> {
        let [encoder, decoder, joiner, tokens] = [files.encoder, files.decoder, files.joiner, files.tokens].map(c_path);
        let (encoder, decoder, joiner, tokens) = (encoder?, decoder?, joiner?, tokens?);
        let keywords = CString::new(keywords).map_err(|_| anyhow!("keywords have a NUL byte"))?;
        // SAFETY: an all-zero config is the documented starting point (null pointers and zeros mean "default").
        let mut padded: PaddedKwsConfig = unsafe { std::mem::zeroed() };
        let c = &mut padded.config;
        c.feat_config = FeatureConfig { sample_rate: crate::SAMPLE_RATE as i32, feature_dim: 80 };
        c.model_config.transducer = TransducerConfig { encoder: encoder.as_ptr(), decoder: decoder.as_ptr(), joiner: joiner.as_ptr() };
        c.model_config.tokens = tokens.as_ptr();
        c.model_config.num_threads = 1;
        c.model_config.provider = c"cpu".as_ptr();
        c.max_active_paths = 4;
        c.num_trailing_blanks = tuning.trailing_blanks;
        c.keywords_score = tuning.score;
        c.keywords_threshold = tuning.threshold;
        c.keywords_buf = keywords.as_ptr();
        c.keywords_buf_size = keywords.as_bytes().len() as i32;
        // SAFETY: the config and every string it points to live until the call returns; the library copies them.
        let ptr = unsafe { (api.create_kws)(&padded.config) };
        if ptr.is_null() {
            bail!("the wake word model could not be loaded (damaged files? delete its folder to fetch it again)");
        }
        // SAFETY: `ptr` is a live spotter.
        let stream = unsafe { (api.create_kws_stream)(ptr) };
        if stream.is_null() {
            // SAFETY: created above, destroyed once.
            unsafe { (api.destroy_kws)(ptr) };
            bail!("could not start a wake word stream");
        }
        Ok(Spotter { api, ptr, stream })
    }

    /// Feed 16 kHz mono samples in -1..1 and decode what is ready. Returns the keyword's name when one was just
    /// spotted (the stream then starts over).
    pub(crate) fn feed(&mut self, samples: &[f32]) -> Option<String> {
        let n = i32::try_from(samples.len()).ok()?;
        // SAFETY: the spotter and stream are alive; `samples` outlives the call that copies them; the result is
        // destroyed before returning.
        unsafe {
            (self.api.online_accept)(self.stream, crate::SAMPLE_RATE as i32, samples.as_ptr(), n);
            let mut found = None;
            while (self.api.kws_ready)(self.ptr, self.stream) != 0 {
                (self.api.kws_decode)(self.ptr, self.stream);
                let r = (self.api.get_keyword)(self.ptr, self.stream);
                if r.is_null() {
                    continue;
                }
                let word = (*r).keyword;
                if !word.is_null() && *word != 0 {
                    found = Some(CStr::from_ptr(word).to_string_lossy().into_owned());
                }
                (self.api.destroy_keyword)(r);
                if found.is_some() {
                    (self.api.kws_reset)(self.ptr, self.stream);
                    break;
                }
            }
            found
        }
    }

    /// Forget what was heard so far (after a pause in the audio fed).
    pub(crate) fn reset(&mut self) {
        // SAFETY: both alive.
        unsafe { (self.api.kws_reset)(self.ptr, self.stream) }
    }
}

impl Drop for Spotter {
    fn drop(&mut self) {
        // SAFETY: created in `new` and destroyed exactly once, the stream first.
        unsafe {
            (self.api.destroy_online_stream)(self.stream);
            (self.api.destroy_kws)(self.ptr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offsets computed from c-api.h of VERSION with Python's ctypes, like the recognizer's.
    #[test]
    fn keyword_spotter_layout_matches_the_c_header() {
        use std::mem::offset_of;
        assert_eq!(size_of::<OnlineModelConfig>(), 144);
        let m = [
            offset_of!(OnlineModelConfig, paraformer),
            offset_of!(OnlineModelConfig, tokens),
            offset_of!(OnlineModelConfig, num_threads),
            offset_of!(OnlineModelConfig, provider),
            offset_of!(OnlineModelConfig, debug),
            offset_of!(OnlineModelConfig, tokens_buf_size),
            offset_of!(OnlineModelConfig, kaldi),
        ];
        assert_eq!(m, [24, 48, 56, 64, 72, 112, 136]);
        assert_eq!(size_of::<KwsConfig>(), 192);
        let k = [
            offset_of!(KwsConfig, model_config),
            offset_of!(KwsConfig, max_active_paths),
            offset_of!(KwsConfig, num_trailing_blanks),
            offset_of!(KwsConfig, keywords_score),
            offset_of!(KwsConfig, keywords_threshold),
            offset_of!(KwsConfig, keywords_file),
            offset_of!(KwsConfig, keywords_buf),
            offset_of!(KwsConfig, keywords_buf_size),
        ];
        assert_eq!(k, [8, 152, 156, 160, 164, 168, 176, 184]);
    }

    /// Offsets computed from c-api.h of VERSION with Python's ctypes (which follows the C ABI layout rules).
    #[test]
    fn layout_matches_the_c_header() {
        use std::mem::offset_of;
        assert_eq!(size_of::<RecognizerConfig>(), 640);
        let r = [
            offset_of!(RecognizerConfig, model_config),
            offset_of!(RecognizerConfig, lm_config),
            offset_of!(RecognizerConfig, decoding_method),
            offset_of!(RecognizerConfig, hotwords_score),
            offset_of!(RecognizerConfig, blank_penalty),
            offset_of!(RecognizerConfig, hr),
            offset_of!(RecognizerConfig, ctc_fst_decoder_config),
        ];
        assert_eq!(r, [8, 528, 544, 568, 592, 600, 624]);
        let m = [
            offset_of!(ModelConfig, whisper),
            offset_of!(ModelConfig, tokens),
            offset_of!(ModelConfig, num_threads),
            offset_of!(ModelConfig, provider),
            offset_of!(ModelConfig, sense_voice),
            offset_of!(ModelConfig, canary),
            offset_of!(ModelConfig, funasr_nano),
            offset_of!(ModelConfig, qwen3_asr),
            offset_of!(ModelConfig, cohere_transcribe),
            offset_of!(ModelConfig, kaldi),
        ];
        assert_eq!(m, [40, 96, 104, 112, 152, 248, 312, 408, 472, 512]);
    }
}
