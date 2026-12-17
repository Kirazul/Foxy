//! A minimal binding to the sherpa-onnx C API (offline recognizer only), loaded at run time from Foxy's voice
//! folder so foxy.exe itself links nothing heavy and starts fine without it.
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

type GetVersionStr = unsafe extern "C" fn() -> *const c_char;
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

impl Recognizer {
    pub(crate) fn new(api: &'static Api, files: &TransducerFiles, threads: i32) -> Result<Recognizer> {
        let [encoder, decoder, joiner, tokens] = [files.encoder, files.decoder, files.joiner, files.tokens].map(c_path);
        let (encoder, decoder, joiner, tokens) = (encoder?, decoder?, joiner?, tokens?);
        // SAFETY: an all-zero config is the documented starting point (null pointers and zeros mean "default").
        let mut padded: PaddedConfig = unsafe { std::mem::zeroed() };
        let c = &mut padded.config;
        c.feat_config = FeatureConfig { sample_rate: crate::SAMPLE_RATE as i32, feature_dim: 80 };
        c.model_config.transducer = TransducerConfig { encoder: encoder.as_ptr(), decoder: decoder.as_ptr(), joiner: joiner.as_ptr() };
        c.model_config.tokens = tokens.as_ptr();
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

#[cfg(test)]
mod tests {
    use super::*;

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
