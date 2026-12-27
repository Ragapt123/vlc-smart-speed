//! Zero-crate **Silero VAD v5** neural dialogue detector using Windows' built-in
//! `onnxruntime.dll` (verified against ONNX Runtime 1.17 `onnxruntime_c_api.h`).
//!
//! Why Silero VAD v5 beats energy/bandpass heuristics for movies:
//! - Trained specifically on real-world speech vs background music, groans,
//!   screams, laughter, explosions, rain, and sound effects.
//! - Runs streaming at 16 kHz in 512-sample (32 ms) chunks with a 64-sample
//!   context window (`[1, 576]`) and LSTM hidden state (`[2, 1, 128]`).
//! - Typical inference time: < 0.5 ms per 32 ms chunk on CPU (single thread).
//!
//! If `onnxruntime.dll` or `silero_vad.onnx` is unavailable, callers cleanly
//! fall back to the built-in DSP VAD (`vad.rs`).

#![allow(non_snake_case, dead_code)]

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::PathBuf;

// --- Minimal Win32 FFI for locating our DLL and loading `onnxruntime.dll` ---
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
    fn GetModuleHandleExW(dw_flags: u32, lp_module_name: *const u16, ph_module: *mut *mut c_void) -> i32;
    fn GetModuleFileNameW(h_module: *mut c_void, lp_filename: *mut u16, n_size: u32) -> u32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns the path to `silero_vad.onnx` located alongside our plugin DLL.
pub fn locate_model_path() -> Option<PathBuf> {
    unsafe {
        let mut hmod: *mut c_void = core::ptr::null_mut();
        let addr = locate_model_path as *const () as *const u16;
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr,
            &mut hmod,
        ) == 0
        {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let len = GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let dll_path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        let dir = dll_path.parent()?;
        let candidate = dir.join("silero_vad.onnx");
        if candidate.is_file() {
            return Some(candidate);
        }
        None
    }
}

// --- ONNX Runtime 1.17 C ABI constants ---
const ORT_API_VERSION: u32 = 17;
const ORT_LOGGING_LEVEL_ERROR: c_int = 3;
const ORT_ENABLE_ALL: c_int = 99;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: c_int = 1;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64: c_int = 7;
const ORT_ARENA_ALLOCATOR: c_int = 1;
const ORT_MEM_TYPE_DEFAULT: c_int = 0;

// Verified indices into `struct OrtApi` (ONNX Runtime v1.17.3 `onnxruntime_c_api.h`)
const IDX_GET_ERROR_MESSAGE: usize = 2;
const IDX_CREATE_ENV: usize = 3;
const IDX_CREATE_SESSION: usize = 7;
const IDX_RUN: usize = 9;
const IDX_CREATE_SESSION_OPTIONS: usize = 10;
const IDX_SET_GRAPH_OPT_LEVEL: usize = 23;
const IDX_SET_INTRA_OP_THREADS: usize = 24;
const IDX_SET_INTER_OP_THREADS: usize = 25;
const IDX_CREATE_TENSOR_WITH_DATA: usize = 49;
const IDX_GET_TENSOR_MUTABLE_DATA: usize = 51;
const IDX_CREATE_CPU_MEMORY_INFO: usize = 69;
const IDX_RELEASE_ENV: usize = 92;
const IDX_RELEASE_STATUS: usize = 93;
const IDX_RELEASE_MEMORY_INFO: usize = 94;
const IDX_RELEASE_SESSION: usize = 95;
const IDX_RELEASE_VALUE: usize = 96;
const IDX_RELEASE_SESSION_OPTIONS: usize = 100;

#[repr(C)]
struct OrtApiBase {
    get_api: unsafe extern "system" fn(version: u32) -> *const *const c_void,
    get_version_string: unsafe extern "system" fn() -> *const c_char,
}

type FnGetApiBase = unsafe extern "system" fn() -> *const OrtApiBase;
type FnGetErrorMessage = unsafe extern "system" fn(*const c_void) -> *const c_char;
type FnCreateEnv = unsafe extern "system" fn(c_int, *const c_char, *mut *mut c_void) -> *mut c_void;
type FnCreateSessionOptions = unsafe extern "system" fn(*mut *mut c_void) -> *mut c_void;
type FnSetGraphOpt = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type FnSetThreads = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type FnCreateSession = unsafe extern "system" fn(*mut c_void, *const u16, *const c_void, *mut *mut c_void) -> *mut c_void;
type FnCreateCpuMemInfo = unsafe extern "system" fn(c_int, c_int, *mut *mut c_void) -> *mut c_void;
type FnCreateTensor = unsafe extern "system" fn(
    *const c_void,
    *mut c_void,
    usize,
    *const i64,
    usize,
    c_int,
    *mut *mut c_void,
) -> *mut c_void;
type FnRun = unsafe extern "system" fn(
    *mut c_void,
    *const c_void,
    *const *const c_char,
    *const *const c_void,
    usize,
    *const *const c_char,
    usize,
    *mut *mut c_void,
) -> *mut c_void;
type FnGetTensorData = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> *mut c_void;
type FnRelease = unsafe extern "system" fn(*mut c_void);

struct OrtFns {
    get_error_message: FnGetErrorMessage,
    create_env: FnCreateEnv,
    create_session_options: FnCreateSessionOptions,
    set_graph_opt: FnSetGraphOpt,
    set_intra_threads: FnSetThreads,
    set_inter_threads: FnSetThreads,
    create_session: FnCreateSession,
    create_cpu_mem_info: FnCreateCpuMemInfo,
    create_tensor: FnCreateTensor,
    run: FnRun,
    get_tensor_data: FnGetTensorData,
    release_env: FnRelease,
    release_status: FnRelease,
    release_mem_info: FnRelease,
    release_session: FnRelease,
    release_value: FnRelease,
    release_session_options: FnRelease,
}

unsafe fn load_ort_fns() -> Result<(OrtFns, String), String> {
    let dll_name = to_wide("onnxruntime.dll");
    let hmod = LoadLibraryW(dll_name.as_ptr());
    if hmod.is_null() {
        return Err("onnxruntime.dll not found".into());
    }
    let sym = GetProcAddress(hmod, c"OrtGetApiBase".as_ptr());
    if sym.is_null() {
        return Err("OrtGetApiBase symbol missing".into());
    }
    let get_base: FnGetApiBase = core::mem::transmute(sym);
    let base = get_base();
    if base.is_null() {
        return Err("OrtGetApiBase returned NULL".into());
    }
    let ver = CStr::from_ptr(((*base).get_version_string)()).to_string_lossy().into_owned();
    let table = ((*base).get_api)(ORT_API_VERSION);
    if table.is_null() {
        return Err(format!("ORT API v{ORT_API_VERSION} unsupported by {ver}"));
    }
    let fns = OrtFns {
        get_error_message: core::mem::transmute(*table.add(IDX_GET_ERROR_MESSAGE)),
        create_env: core::mem::transmute(*table.add(IDX_CREATE_ENV)),
        create_session_options: core::mem::transmute(*table.add(IDX_CREATE_SESSION_OPTIONS)),
        set_graph_opt: core::mem::transmute(*table.add(IDX_SET_GRAPH_OPT_LEVEL)),
        set_intra_threads: core::mem::transmute(*table.add(IDX_SET_INTRA_OP_THREADS)),
        set_inter_threads: core::mem::transmute(*table.add(IDX_SET_INTER_OP_THREADS)),
        create_session: core::mem::transmute(*table.add(IDX_CREATE_SESSION)),
        create_cpu_mem_info: core::mem::transmute(*table.add(IDX_CREATE_CPU_MEMORY_INFO)),
        create_tensor: core::mem::transmute(*table.add(IDX_CREATE_TENSOR_WITH_DATA)),
        run: core::mem::transmute(*table.add(IDX_RUN)),
        get_tensor_data: core::mem::transmute(*table.add(IDX_GET_TENSOR_MUTABLE_DATA)),
        release_env: core::mem::transmute(*table.add(IDX_RELEASE_ENV)),
        release_status: core::mem::transmute(*table.add(IDX_RELEASE_STATUS)),
        release_mem_info: core::mem::transmute(*table.add(IDX_RELEASE_MEMORY_INFO)),
        release_session: core::mem::transmute(*table.add(IDX_RELEASE_SESSION)),
        release_value: core::mem::transmute(*table.add(IDX_RELEASE_VALUE)),
        release_session_options: core::mem::transmute(*table.add(IDX_RELEASE_SESSION_OPTIONS)),
    };
    Ok((fns, ver))
}

unsafe fn check_status(fns: &OrtFns, status: *mut c_void) -> Result<(), String> {
    if status.is_null() {
        return Ok(());
    }
    let msg = CStr::from_ptr((fns.get_error_message)(status))
        .to_string_lossy()
        .into_owned();
    (fns.release_status)(status);
    Err(msg)
}

/// Official Silero VAD v5 constants for 16 kHz streaming.
pub const SILERO_SAMPLE_RATE: usize = 16_000;
pub const SILERO_WINDOW: usize = 512; // 32 ms @ 16 kHz
const SILERO_CONTEXT: usize = 64;
const STATE_LEN: usize = 2 * 1 * 128;

pub struct SileroVad {
    fns: OrtFns,
    env: *mut c_void,
    opts: *mut c_void,
    session: *mut c_void,
    mem_info: *mut c_void,
    pub ort_version: String,

    // Persistent streaming LSTM state & 64-sample context buffer
    state: Vec<f32>,
    context: [f32; SILERO_CONTEXT],
    input_buf: [f32; SILERO_CONTEXT + SILERO_WINDOW],
    sr_val: [i64; 1],

    in_names: [CString; 3],
    out_names: [CString; 2],

    // Post-model hysteresis & smoothing for clean movie dialogue gating
    smoothed_prob: f32,
    is_speech: bool,
    confirm_chunks: u32,
}

unsafe impl Send for SileroVad {}

impl SileroVad {
    pub fn load(model_path: &std::path::Path) -> Result<Self, String> {
        let (fns, ort_version) = unsafe { load_ort_fns()? };
        let model_wide = to_wide(&model_path.to_string_lossy());

        let mut env: *mut c_void = core::ptr::null_mut();
        let mut opts: *mut c_void = core::ptr::null_mut();
        let mut session: *mut c_void = core::ptr::null_mut();
        let mut mem_info: *mut c_void = core::ptr::null_mut();

        unsafe {
            check_status(
                &fns,
                (fns.create_env)(ORT_LOGGING_LEVEL_ERROR, c"smart_speed_vad".as_ptr(), &mut env),
            )?;
            if let Err(e) = check_status(&fns, (fns.create_session_options)(&mut opts)) {
                (fns.release_env)(env);
                return Err(e);
            }
            let _ = check_status(&fns, (fns.set_graph_opt)(opts, ORT_ENABLE_ALL));
            let _ = check_status(&fns, (fns.set_intra_threads)(opts, 1));
            let _ = check_status(&fns, (fns.set_inter_threads)(opts, 1));

            if let Err(e) = check_status(&fns, (fns.create_session)(env, model_wide.as_ptr(), opts, &mut session)) {
                (fns.release_session_options)(opts);
                (fns.release_env)(env);
                return Err(format!("CreateSession failed: {e}"));
            }

            if let Err(e) = check_status(
                &fns,
                (fns.create_cpu_mem_info)(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut mem_info),
            ) {
                (fns.release_session)(session);
                (fns.release_session_options)(opts);
                (fns.release_env)(env);
                return Err(e);
            }
        }

        Ok(Self {
            fns,
            env,
            opts,
            session,
            mem_info,
            ort_version,
            state: vec![0.0f32; STATE_LEN],
            context: [0.0f32; SILERO_CONTEXT],
            input_buf: [0.0f32; SILERO_CONTEXT + SILERO_WINDOW],
            sr_val: [SILERO_SAMPLE_RATE as i64],
            in_names: [
                CString::new("input").unwrap(),
                CString::new("state").unwrap(),
                CString::new("sr").unwrap(),
            ],
            out_names: [
                CString::new("output").unwrap(),
                CString::new("stateN").unwrap(),
            ],
            smoothed_prob: 0.0,
            is_speech: false,
            confirm_chunks: 0,
        })
    }

    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
        self.smoothed_prob = 0.0;
        self.is_speech = false;
        self.confirm_chunks = 0;
    }

    /// Runs one streaming Silero VAD v5 inference step on 512 mono 16 kHz samples.
    /// Returns raw speech probability in `[0.0, 1.0]`.
    pub fn predict_chunk(&mut self, chunk: &[f32; SILERO_WINDOW]) -> Result<f32, String> {
        self.input_buf[..SILERO_CONTEXT].copy_from_slice(&self.context);
        self.input_buf[SILERO_CONTEXT..].copy_from_slice(chunk);
        self.context.copy_from_slice(&chunk[SILERO_WINDOW - SILERO_CONTEXT..]);

        let in_shape: [i64; 2] = [1, (SILERO_CONTEXT + SILERO_WINDOW) as i64];
        let state_shape: [i64; 3] = [2, 1, 128];
        let sr_shape: [i64; 0] = [];

        unsafe {
            let mut t_input: *mut c_void = core::ptr::null_mut();
            let mut t_state: *mut c_void = core::ptr::null_mut();
            let mut t_sr: *mut c_void = core::ptr::null_mut();

            check_status(
                &self.fns,
                (self.fns.create_tensor)(
                    self.mem_info,
                    self.input_buf.as_mut_ptr() as *mut c_void,
                    self.input_buf.len() * core::mem::size_of::<f32>(),
                    in_shape.as_ptr(),
                    in_shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut t_input,
                ),
            )?;

            if let Err(e) = check_status(
                &self.fns,
                (self.fns.create_tensor)(
                    self.mem_info,
                    self.state.as_mut_ptr() as *mut c_void,
                    self.state.len() * core::mem::size_of::<f32>(),
                    state_shape.as_ptr(),
                    state_shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut t_state,
                ),
            ) {
                (self.fns.release_value)(t_input);
                return Err(e);
            }

            if let Err(e) = check_status(
                &self.fns,
                (self.fns.create_tensor)(
                    self.mem_info,
                    self.sr_val.as_mut_ptr() as *mut c_void,
                    core::mem::size_of::<i64>(),
                    sr_shape.as_ptr(),
                    sr_shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                    &mut t_sr,
                ),
            ) {
                (self.fns.release_value)(t_state);
                (self.fns.release_value)(t_input);
                return Err(e);
            }

            let in_name_ptrs: [*const c_char; 3] = [
                self.in_names[0].as_ptr(),
                self.in_names[1].as_ptr(),
                self.in_names[2].as_ptr(),
            ];
            let in_vals: [*const c_void; 3] = [t_input, t_state, t_sr];
            let out_name_ptrs: [*const c_char; 2] = [
                self.out_names[0].as_ptr(),
                self.out_names[1].as_ptr(),
            ];
            let mut out_vals: [*mut c_void; 2] = [core::ptr::null_mut(), core::ptr::null_mut()];

            let run_res = check_status(
                &self.fns,
                (self.fns.run)(
                    self.session,
                    core::ptr::null(),
                    in_name_ptrs.as_ptr(),
                    in_vals.as_ptr(),
                    3,
                    out_name_ptrs.as_ptr(),
                    2,
                    out_vals.as_mut_ptr(),
                ),
            );

            (self.fns.release_value)(t_sr);
            (self.fns.release_value)(t_state);
            (self.fns.release_value)(t_input);
            run_res?;

            let mut prob = 0.0f32;
            let mut prob_ptr: *mut c_void = core::ptr::null_mut();
            if check_status(&self.fns, (self.fns.get_tensor_data)(out_vals[0], &mut prob_ptr)).is_ok()
                && !prob_ptr.is_null()
            {
                prob = *(prob_ptr as *const f32);
            }

            let mut state_ptr: *mut c_void = core::ptr::null_mut();
            if check_status(&self.fns, (self.fns.get_tensor_data)(out_vals[1], &mut state_ptr)).is_ok()
                && !state_ptr.is_null()
            {
                let next_state = core::slice::from_raw_parts(state_ptr as *const f32, STATE_LEN);
                self.state.copy_from_slice(next_state);
            }

            (self.fns.release_value)(out_vals[0]);
            (self.fns.release_value)(out_vals[1]);
            Ok(prob.clamp(0.0, 1.0))
        }
    }

    /// Processes a 512-sample chunk and returns `(is_speech, smoothed_prob)`.
    /// `sensitivity` in `[0.1, 1.0]` maps cleanly to Silero's threshold:
    /// - `0.1` (strict — dialogue only, ignores faint chatter/singing) -> onset `0.78`
    /// - `0.5` (balanced default) -> onset `0.54`
    /// - `1.0` (sensitive — catches soft whispers) -> onset `0.26`
    pub fn classify_chunk(&mut self, chunk: &[f32; SILERO_WINDOW], sensitivity: f32) -> Result<(bool, f32), String> {
        let raw = self.predict_chunk(chunk)?;
        let alpha = if raw > self.smoothed_prob { 0.45 } else { 0.25 };
        self.smoothed_prob += alpha * (raw - self.smoothed_prob);

        let sens = sensitivity.clamp(0.1, 1.0);
        let onset = (0.84 - sens * 0.58).clamp(0.24, 0.80);
        let offset = (onset - 0.16).max(0.10);

        if !self.is_speech {
            if self.smoothed_prob >= onset {
                self.confirm_chunks += 1;
                // Require 5 consecutive 32ms chunks (~160 ms) of sustained neural speech
                // probability to reject music attack transients, groans, and short grunts.
                if self.confirm_chunks >= 5 {
                    self.is_speech = true;
                    self.confirm_chunks = 0;
                }
            } else {
                self.confirm_chunks = 0;
            }
        } else if self.smoothed_prob < offset {
            self.is_speech = false;
            self.confirm_chunks = 0;
        }

        Ok((self.is_speech, self.smoothed_prob))
    }
}

impl Drop for SileroVad {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_info.is_null() {
                (self.fns.release_mem_info)(self.mem_info);
            }
            if !self.session.is_null() {
                (self.fns.release_session)(self.session);
            }
            if !self.opts.is_null() {
                (self.fns.release_session_options)(self.opts);
            }
            if !self.env.is_null() {
                (self.fns.release_env)(self.env);
            }
        }
    }
}

/// Lightweight streaming anti-aliased resampler (`any Hz -> 16 kHz`) that emits
/// exact 512-sample chunks for Silero VAD v5.
pub struct Resampler16k {
    ratio: f64,
    phase: f64,
    prev_sample: f32,
    // 2nd-order Butterworth anti-alias low-pass (~7.2 kHz)
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
    chunk: [f32; SILERO_WINDOW],
    chunk_len: usize,
}

impl Resampler16k {
    pub fn new(input_rate: u32) -> Self {
        let sr = (input_rate.max(8000)) as f32;
        let fc = (7200.0_f32).min(sr * 0.45);
        let w0 = 2.0 * core::f32::consts::PI * fc / sr;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * 0.7071);
        let a0 = 1.0 + alpha;
        Self {
            ratio: sr as f64 / SILERO_SAMPLE_RATE as f64,
            phase: 0.0,
            prev_sample: 0.0,
            b0: ((1.0 - cos_w) * 0.5) / a0,
            b1: (1.0 - cos_w) / a0,
            b2: ((1.0 - cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
            chunk: [0.0; SILERO_WINDOW],
            chunk_len: 0,
        }
    }

    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.prev_sample = 0.0;
        self.z1 = 0.0;
        self.z2 = 0.0;
        self.chunk_len = 0;
    }

    #[inline]
    pub fn push_sample<F: FnMut([f32; SILERO_WINDOW])>(&mut self, sample: f32, mut on_chunk: F) {
        let x = if sample.is_finite() { sample.clamp(-1.5, 1.5) } else { 0.0 };
        let filtered = if self.ratio > 1.05 {
            let y = self.b0 * x + self.z1;
            self.z1 = self.b1 * x - self.a1 * y + self.z2;
            self.z2 = self.b2 * x - self.a2 * y;
            y
        } else {
            x
        };

        while self.phase <= 0.0 {
            let frac = (1.0 + self.phase).clamp(0.0, 1.0) as f32;
            let interp = self.prev_sample + (filtered - self.prev_sample) * frac;
            self.chunk[self.chunk_len] = interp;
            self.chunk_len += 1;
            if self.chunk_len == SILERO_WINDOW {
                self.chunk_len = 0;
                on_chunk(self.chunk);
            }
            self.phase += self.ratio;
        }
        self.phase -= 1.0;
        self.prev_sample = filtered;
    }
}

/// Checks `GetModuleHandle` usage compiles cleanly without unused warnings.
#[allow(dead_code)]
fn _unused_check(_: c_uint) {}
