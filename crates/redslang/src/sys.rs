//! Declarations for `shim/shim.cpp`; the structs mirror its `rs_*` types field for field.

use std::ffi::{c_char, c_void};

pub(crate) const RS_DIAGNOSTICS: u32 = 0;
pub(crate) const RS_CODE: u32 = 1;
pub(crate) const RS_REFLECTION: u32 = 2;
pub(crate) const RS_MESSAGE: u32 = 3;
pub(crate) const RS_DECLARATIONS: u32 = 4;
pub(crate) const RS_ENTRY_POINT: u32 = 5;
pub(crate) const RS_MODULE: u32 = 6;
pub(crate) const RS_IR_PATH: u32 = 7;
pub(crate) const RS_IR: u32 = 8;

pub(crate) const RS_OK: i32 = 0;
pub(crate) const RS_COMPILE_FAILED: i32 = 1;
pub(crate) const RS_INVALID: i32 = 2;

pub(crate) type ReadFn = unsafe extern "C" fn(
    user: *mut c_void,
    path: *const c_char,
    data: *mut *const u8,
    len: *mut usize,
) -> i32;
pub(crate) type CachedFn = unsafe extern "C" fn(user: *mut c_void, path: *const c_char) -> u8;
pub(crate) type KeepFn =
    unsafe extern "C" fn(user: *mut c_void, diagnostics: *const c_char, len: usize) -> u8;
pub(crate) type SinkFn = unsafe extern "C" fn(
    user: *mut c_void,
    kind: u32,
    index: usize,
    data: *const c_void,
    len: usize,
);

#[repr(C)]
pub(crate) struct RsTarget {
    pub format: i32,
    pub profile: *const c_char,
    pub direct: u8,
}

#[repr(C)]
pub(crate) struct RsEntryPoint {
    pub name: *const c_char,
    pub stage: u32,
}

#[repr(C)]
pub(crate) struct RsRequest {
    pub source_name: *const c_char,
    pub module_name: *const c_char,
    pub source: *const c_char,
    pub source_len: usize,
    pub targets: *const RsTarget,
    pub target_count: usize,
    pub search_paths: *const *const c_char,
    pub search_path_count: usize,
    pub macro_names: *const *const c_char,
    pub macro_values: *const *const c_char,
    pub macro_count: usize,
    pub entry_points: *const RsEntryPoint,
    pub entry_point_count: usize,
    pub matrix_layout: u32,
    pub optimization: i32,
    pub debug_info: i32,
    pub line_directives: u8,
    pub reflection: u8,
    pub warnings_as_errors: u8,
    pub dynamic_dispatch: u8,
    pub declarations: u8,
    pub capture_ir: u8,
    pub interfaces: *const *const c_char,
    pub interface_count: usize,
    pub read: ReadFn,
    pub cached: CachedFn,
    pub keep: KeepFn,
    pub read_user: *mut c_void,
}

unsafe extern "C" {
    pub(crate) safe fn rs_slang_version() -> *const c_char;
    pub(crate) fn rs_global_session_create(
        out: *mut *mut c_void,
        cpu_prelude: *const c_char,
    ) -> i32;
    pub(crate) fn rs_global_session_release(global: *mut c_void);
    pub(crate) fn rs_compile(
        global: *mut c_void,
        request: *const RsRequest,
        sink: SinkFn,
        sink_user: *mut c_void,
    ) -> i32;
}
