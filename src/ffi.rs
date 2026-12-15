#[cfg(feature = "compiler")]
use crate::compiler;
use crate::ir::{Bundle, StyleValue};
use crate::protocol::{InputEvent, JsonInputEvent, Route};
use crate::signing;
use crate::vm::Vm;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::slice;

/// Opaque handle to a live Yuai VM instance across the C FFI boundary.
pub struct YuaiVmHandle {
    inner: Vm,
}

fn to_c_string(s: String) -> *mut c_char {
    CString::new(s)
        .unwrap_or_else(|_| CString::new("{}").unwrap())
        .into_raw()
}

fn to_owned_bytes(mut vec: Vec<u8>, out_len: *mut usize) -> *mut u8 {
    vec.shrink_to_fit();
    let len = vec.len();
    let ptr = vec.as_mut_ptr();
    std::mem::forget(vec);
    if !out_len.is_null() {
        unsafe { *out_len = len };
    }
    ptr
}

/// Compile `.yuai` source UTF-8 bytes into `.ybc` bundle bytes.
/// Returns NULL on error. Caller frees with `yuai_bytes_free(ptr, len)`.
#[cfg(feature = "compiler")]
#[no_mangle]
pub extern "C" fn yuai_compile(
    src_ptr: *const u8,
    src_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    if src_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let bytes = unsafe { slice::from_raw_parts(src_ptr, src_len) };
    let Ok(src) = std::str::from_utf8(bytes) else {
        return std::ptr::null_mut();
    };
    let Ok(bundle) = compiler::compile(src) else {
        return std::ptr::null_mut();
    };
    let Ok(encoded) = bundle.to_bytes() else {
        return std::ptr::null_mut();
    };
    to_owned_bytes(encoded, out_len)
}

/// Sign `.ysnap` bytes with HMAC-SHA256. Caller frees with `yuai_bytes_free`.
#[no_mangle]
pub extern "C" fn yuai_snapshot_sign(
    snap_ptr: *const u8,
    snap_len: usize,
    secret_ptr: *const u8,
    secret_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    if snap_ptr.is_null() || secret_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let snap = unsafe { slice::from_raw_parts(snap_ptr, snap_len) };
    let secret = unsafe { slice::from_raw_parts(secret_ptr, secret_len) };
    to_owned_bytes(signing::sign_snapshot(snap, secret), out_len)
}

/// Verify an HMAC-SHA256 signed snapshot. Returns NULL on forgery/error.
#[no_mangle]
pub extern "C" fn yuai_snapshot_verify(
    signed_ptr: *const u8,
    signed_len: usize,
    secret_ptr: *const u8,
    secret_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    if signed_ptr.is_null() || secret_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let signed = unsafe { slice::from_raw_parts(signed_ptr, signed_len) };
    let secret = unsafe { slice::from_raw_parts(secret_ptr, secret_len) };
    let Ok(payload) = signing::verify_snapshot(signed, secret) else {
        return std::ptr::null_mut();
    };
    to_owned_bytes(payload.to_vec(), out_len)
}

/// Initialize a new Yuai VM from `.ybc` bundle bytes and an optional JSON route string.
/// Writes the initial OutputBatch JSON into `*out_batch_json` (caller frees with `yuai_string_free`).
#[no_mangle]
pub extern "C" fn yuai_vm_init(
    bundle_ptr: *const u8,
    bundle_len: usize,
    route_json: *const c_char,
    out_batch_json: *mut *mut c_char,
) -> *mut YuaiVmHandle {
    if bundle_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let bytes = unsafe { slice::from_raw_parts(bundle_ptr, bundle_len) };
    let Ok(bundle) = Bundle::from_bytes(bytes) else {
        return std::ptr::null_mut();
    };
    let route = if !route_json.is_null() {
        unsafe { CStr::from_ptr(route_json) }
            .to_str()
            .ok()
            .and_then(|s| serde_json::from_str::<Route>(s).ok())
            .unwrap_or_default()
    } else {
        Route::default()
    };

    let (vm, batch) = Vm::init(bundle, route);
    if !out_batch_json.is_null() {
        unsafe { *out_batch_json = to_c_string(batch.to_json().to_string()) };
    }
    Box::into_raw(Box::new(YuaiVmHandle { inner: vm }))
}

/// Restore a Yuai VM from `.ybc` bundle bytes and `.ysnap` snapshot bytes.
#[no_mangle]
pub extern "C" fn yuai_vm_restore(
    bundle_ptr: *const u8,
    bundle_len: usize,
    snap_ptr: *const u8,
    snap_len: usize,
) -> *mut YuaiVmHandle {
    if bundle_ptr.is_null() || snap_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let bundle_bytes = unsafe { slice::from_raw_parts(bundle_ptr, bundle_len) };
    let snap_bytes = unsafe { slice::from_raw_parts(snap_ptr, snap_len) };
    let Ok(bundle) = Bundle::from_bytes(bundle_bytes) else {
        return std::ptr::null_mut();
    };
    let Ok(vm) = Vm::restore(bundle, snap_bytes) else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(YuaiVmHandle { inner: vm }))
}

/// Dispatch a JSON `InputEvent` and return the `OutputBatch` as a JSON C string.
#[no_mangle]
pub extern "C" fn yuai_vm_dispatch(
    vm: *mut YuaiVmHandle,
    input_json: *const c_char,
) -> *mut c_char {
    if vm.is_null() || input_json.is_null() {
        return std::ptr::null_mut();
    }
    let handle = unsafe { &mut *vm };
    let Ok(s) = unsafe { CStr::from_ptr(input_json) }.to_str() else {
        return std::ptr::null_mut();
    };
    let Ok(json_ev) = serde_json::from_str::<JsonInputEvent>(s) else {
        return std::ptr::null_mut();
    };
    let ev: InputEvent = json_ev.into();
    let batch = handle.inner.dispatch(ev);
    to_c_string(batch.to_json().to_string())
}

/// Return the current rendered node tree + static style table + active demands as JSON.
/// Ideal for declarative native UI drivers (SwiftUI, Jetpack Compose).
#[no_mangle]
pub extern "C" fn yuai_vm_tree_json(vm: *const YuaiVmHandle) -> *mut c_char {
    if vm.is_null() {
        return std::ptr::null_mut();
    }
    let handle = unsafe { &*vm };
    let mut styles: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for comp in &handle.inner.bundle.components {
        for sdef in &comp.styles {
            let mut props = BTreeMap::new();
            for p in &sdef.props {
                if let StyleValue::Static(v) = &p.value {
                    props.insert(p.name.clone(), v.clone());
                }
            }
            styles.insert(sdef.class_name.clone(), props);
        }
    }
    let active_demands: Vec<_> = handle
        .inner
        .active_demands
        .iter()
        .map(|(id, d)| {
            let mut json_args = serde_json::Map::new();
            for (k, v) in &d.args {
                json_args.insert(k.clone(), v.to_json());
            }
            serde_json::json!({
                "demand_id": id,
                "source": d.source,
                "query": d.query,
                "args": json_args,
            })
        })
        .collect();

    let payload = serde_json::json!({
        "nodes": handle.inner.rendered.iter().map(|n| n.to_json()).collect::<Vec<_>>(),
        "styles": styles,
        "active_demands": active_demands,
    });
    to_c_string(payload.to_string())
}

/// Serialize the VM's full state to `.ysnap` bytes. Caller frees with `yuai_bytes_free`.
#[no_mangle]
pub extern "C" fn yuai_vm_snapshot(vm: *const YuaiVmHandle, out_len: *mut usize) -> *mut u8 {
    if vm.is_null() {
        return std::ptr::null_mut();
    }
    let handle = unsafe { &*vm };
    let Ok(bytes) = handle.inner.snapshot() else {
        return std::ptr::null_mut();
    };
    to_owned_bytes(bytes, out_len)
}

#[no_mangle]
pub extern "C" fn yuai_vm_free(vm: *mut YuaiVmHandle) {
    if !vm.is_null() {
        unsafe { drop(Box::from_raw(vm)) };
    }
}

#[no_mangle]
pub extern "C" fn yuai_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe { drop(CString::from_raw(ptr)) };
    }
}

#[no_mangle]
pub extern "C" fn yuai_bytes_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        unsafe { drop(Vec::from_raw_parts(ptr, len, len)) };
    }
}
