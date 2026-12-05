use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::ipc::MozcIpcClient;
use crate::session::MozcSessionPool;
use crate::types::{
    ConfigField, ConfigFieldKind, ConfigSchema, ConvertOutput, ConvertRequest,
    NativeModuleManifest, PluginMetadata, PreeditBuffer, PreeditOp, Segment,
    SessionIntentContextOwned, SessionIntentOutcome, SessionState, SlotKind,
};

fn build_manifest() -> NativeModuleManifest {
    NativeModuleManifest {
        plugins: vec![
            PluginMetadata {
                id: "mozc.preedit".into(),
                name: "Mozc Preedit (mozc_server)".into(),
                version: "0.1.0".into(),
                provides: vec![SlotKind::Preedit],
                config_schema: ConfigSchema {
                    plugin_id: "mozc.preedit".into(),
                    display_name: "Mozc Preedit".into(),
                    description: Some("Uses mozc_server romaji/kana composition state".into()),
                    fields: Vec::new(),
                    custom_actions: Vec::new(),
                },
            },
            PluginMetadata {
                id: "mozc.segmenter".into(),
                name: "Mozc Segmenter (mozc_server)".into(),
                version: "0.1.0".into(),
                provides: vec![SlotKind::Segmenter],
                config_schema: ConfigSchema {
                    plugin_id: "mozc.segmenter".into(),
                    display_name: "Mozc Segmenter".into(),
                    description: Some("Uses mozc_server morphological segmentation".into()),
                    fields: Vec::new(),
                    custom_actions: Vec::new(),
                },
            },
            PluginMetadata {
                id: "mozc.converter".into(),
                name: "Mozc Converter (mozc_server)".into(),
                version: "0.1.0".into(),
                provides: vec![SlotKind::Converter],
                config_schema: ConfigSchema {
                    plugin_id: "mozc.converter".into(),
                    display_name: "Mozc Converter (mozc_server)".into(),
                    description: Some(
                        "Connects to existing mozc_server to run full Mozc conversion, prediction, and learning while keeping Keymap separate".into(),
                    ),
                    fields: vec![ConfigField {
                        key: "page_size".into(),
                        label: "Candidates Per Page (Mozc Request)".into(),
                        description: None,
                        spec: ConfigFieldKind::IntRange {
                            min: 1,
                            max: 9,
                            step: 1,
                            default: 9,
                        },
                    }],
                    custom_actions: Vec::new(),
                },
            },
        ],
    }
}

struct ModuleHandle {
    pool: MozcSessionPool,
}

fn alloc_c_string(s: String, out_ptr: *mut *mut c_char, out_len: *mut usize) {
    let bytes = s.into_bytes();
    let len = bytes.len();
    let boxed = bytes.into_boxed_slice();
    let raw = Box::into_raw(boxed) as *mut c_char;
    unsafe {
        if !out_ptr.is_null() {
            *out_ptr = raw;
        }
        if !out_len.is_null() {
            *out_len = len;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_abi_version() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_manifest_json(
    out_ptr: *mut *mut c_char,
    out_len: *mut usize,
) -> bool {
    match serde_json::to_string(&build_manifest()) {
        Ok(json) => {
            alloc_c_string(json, out_ptr, out_len);
            true
        }
        Err(_) => false,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_create(
    config_json: *const c_char,
    config_len: usize,
    err_ptr: *mut *mut c_char,
    err_len: *mut usize,
) -> *mut c_void {
    let cfg_str = if config_json.is_null() || config_len == 0 {
        "{}"
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(config_json as *const u8, config_len) };
        match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                alloc_c_string(e.to_string(), err_ptr, err_len);
                return ptr::null_mut();
            }
        }
    };

    let pool = MozcSessionPool::new(MozcIpcClient::new(None));
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(cfg_str)
        && let Some(ps) = val
            .get("mozc.converter")
            .and_then(|c| c.get("page_size"))
            .and_then(|v| v.as_u64())
    {
        pool.set_page_size(ps as u32);
    }

    Box::into_raw(Box::new(ModuleHandle { pool })) as *mut c_void
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_call(
    handle: *mut c_void,
    slot_id: *const c_char,
    op: *const c_char,
    input_json: *const c_char,
    input_len: usize,
    out_ptr: *mut *mut c_char,
    out_len: *mut usize,
    err_ptr: *mut *mut c_char,
    err_len: *mut usize,
) -> c_int {
    if handle.is_null() || slot_id.is_null() || op.is_null() {
        alloc_c_string("null argument passed to keybay_module_call".into(), err_ptr, err_len);
        return 1;
    }

    let module = unsafe { &*(handle as *const ModuleHandle) };
    let slot_str = unsafe { CStr::from_ptr(slot_id) }.to_string_lossy();
    let op_str = unsafe { CStr::from_ptr(op) }.to_string_lossy();
    let input_str = if input_json.is_null() || input_len == 0 {
        "{}"
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(input_json as *const u8, input_len) };
        match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                alloc_c_string(e.to_string(), err_ptr, err_len);
                return 1;
            }
        }
    };

    match dispatch_call(&module.pool, &slot_str, &op_str, input_str) {
        Ok(out) => {
            alloc_c_string(out, out_ptr, out_len);
            0
        }
        Err(e) => {
            alloc_c_string(e.to_string(), err_ptr, err_len);
            2
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_destroy(handle: *mut c_void) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle as *mut ModuleHandle)) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_free_str(ptr: *mut c_char, len: usize) {
    if !ptr.is_null() {
        unsafe {
            let slice = std::slice::from_raw_parts_mut(ptr as *mut u8, len);
            drop(Box::from_raw(slice as *mut [u8]));
        }
    }
}

fn dispatch_call(
    pool: &MozcSessionPool,
    _slot_id: &str,
    op: &str,
    input_json: &str,
) -> Result<String> {
    match op {
        "apply_edit" => {
            #[derive(Deserialize)]
            struct Req {
                state: PreeditBuffer,
                #[allow(dead_code)]
                op: PreeditOp,
            }
            let req: Req = serde_json::from_str(input_json)?;
            Ok(serde_json::to_string(&req.state)?)
        }
        "segment" => {
            #[derive(Deserialize)]
            struct Req {
                text: String,
            }
            let req: Req = serde_json::from_str(input_json)?;
            let out = if req.text.is_empty() {
                Vec::new()
            } else {
                vec![Segment {
                    reading: req.text.clone(),
                    start_byte: 0,
                    end_byte: req.text.len(),
                    locked: false,
                }]
            };
            Ok(serde_json::to_string(&out)?)
        }
        "convert" => {
            let req: ConvertRequest = serde_json::from_str(input_json)?;
            let segment_candidates = pool.convert_segments_stateless(&req.segments)?;
            Ok(serde_json::to_string(&ConvertOutput {
                segment_candidates,
                async_pending: false,
            })?)
        }
        "on_commit" => Ok("{}".to_string()),
        "handle_session_intent" => {
            #[derive(Deserialize)]
            struct Req {
                session_id: u64,
                state: SessionState,
                intent: crate::types::Intent,
                context: SessionIntentContextOwned,
            }
            #[derive(Serialize)]
            struct Resp {
                outcome: Option<SessionIntentOutcome>,
                state: SessionState,
            }
            let mut req: Req = serde_json::from_str(input_json)?;
            let outcome = if req.context.preedit_id == "mozc.preedit"
                && req.context.segmenter_id == "mozc.segmenter"
            {
                Some(pool.handle_intent(req.session_id, &mut req.state, &req.intent)?)
            } else {
                None
            };
            Ok(serde_json::to_string(&Resp {
                outcome,
                state: req.state,
            })?)
        }
        "reset_session" => {
            #[derive(Deserialize)]
            struct Req {
                session_id: u64,
            }
            let req: Req = serde_json::from_str(input_json)?;
            pool.reset_session(req.session_id)?;
            Ok("{}".to_string())
        }
        "close_session" => {
            #[derive(Deserialize)]
            struct Req {
                session_id: u64,
            }
            let req: Req = serde_json::from_str(input_json)?;
            pool.close_session(req.session_id);
            Ok("{}".to_string())
        }
        "native_invoke" => {
            #[derive(Deserialize)]
            struct Req {
                method: String,
            }
            let req: Req = serde_json::from_str(input_json)?;
            if req.method == "ping" {
                pool.client().ensure_server()?;
                Ok(r#"{"ok":true,"backend":"mozc_server"}"#.to_string())
            } else {
                anyhow::bail!("unknown mozc native method '{}'", req.method)
            }
        }
        other => anyhow::bail!("unsupported mozc module op '{other}'"),
    }
}
