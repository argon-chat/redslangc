//! Microsoft's `dxcompiler` library, loaded at run time, through `IDxcCompiler3`.

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;

type HResult = i32;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const CLSID_DXC_COMPILER: Guid = Guid(
    0x73e2_2d93,
    0xe6ce,
    0x47f3,
    [0xb5, 0xbf, 0xf0, 0x66, 0x4f, 0x39, 0xc1, 0xb0],
);
const IID_IDXC_COMPILER3: Guid = Guid(
    0x228b_4687,
    0x5a6a,
    0x4730,
    [0x90, 0x0c, 0x97, 0x02, 0xb2, 0x20, 0x3f, 0x54],
);
const IID_IDXC_RESULT: Guid = Guid(
    0x5834_6cda,
    0xdde7,
    0x4497,
    [0x94, 0x61, 0x6f, 0x87, 0xaf, 0x5e, 0x06, 0x59],
);
const IID_IDXC_VERSION_INFO: Guid = Guid(
    0xb04f_5b50,
    0x2059,
    0x4f12,
    [0xa8, 0xff, 0xa1, 0xe0, 0xcd, 0xe1, 0xcc, 0x7e],
);
const IID_IDXC_VERSION_INFO2: Guid = Guid(
    0xfb69_04c4,
    0x42f0,
    0x4b62,
    [0x9c, 0x46, 0x98, 0x3a, 0xf7, 0xda, 0x7c, 0x83],
);

/// `wchar_t`: UTF-16 on Windows, UTF-32 in DXC's Unix builds.
#[cfg(windows)]
type WChar = u16;
#[cfg(not(windows))]
type WChar = u32;

fn wide(s: &str) -> Vec<WChar> {
    #[cfg(windows)]
    let units: Vec<WChar> = s.encode_utf16().collect();
    #[cfg(not(windows))]
    let units: Vec<WChar> = s.chars().map(|c| c as u32).collect();
    units.into_iter().chain([0]).collect()
}

#[repr(C)]
struct DxcBuffer {
    ptr: *const c_void,
    size: usize,
    encoding: u32,
}

const DXC_CP_UTF8: u32 = 65001;

#[repr(C)]
struct IUnknownVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct CompilerVtbl {
    unknown: IUnknownVtbl,
    compile: unsafe extern "system" fn(
        *mut c_void,
        *const DxcBuffer,
        *const *const WChar,
        u32,
        *mut c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
struct OperationResultVtbl {
    unknown: IUnknownVtbl,
    get_status: unsafe extern "system" fn(*mut c_void, *mut HResult) -> HResult,
    get_result: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    get_error_buffer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}

#[repr(C)]
struct BlobVtbl {
    unknown: IUnknownVtbl,
    get_buffer_pointer: unsafe extern "system" fn(*mut c_void) -> *mut c_void,
    get_buffer_size: unsafe extern "system" fn(*mut c_void) -> usize,
}

#[repr(C)]
struct VersionInfoVtbl {
    unknown: IUnknownVtbl,
    get_version: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> HResult,
    get_flags: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
}

#[repr(C)]
struct VersionInfo2Vtbl {
    info: VersionInfoVtbl,
    get_commit_info: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_char) -> HResult,
}

/// An owned COM pointer whose vtable starts with `V`.
struct Com<V>(ptr::NonNull<*const V>);

impl<V> Com<V> {
    /// # Safety
    /// `raw` is null or an owned reference to an object whose vtable is laid out as `V`.
    unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        ptr::NonNull::new(raw.cast()).map(Com)
    }

    fn this(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }

    fn vtbl(&self) -> &V {
        // SAFETY: a live COM object starts with a pointer to its vtable, which outlives it.
        unsafe { &**self.0.as_ptr() }
    }

    fn unknown(&self) -> &IUnknownVtbl {
        // SAFETY: every vtable here starts with IUnknown's three entries (`#[repr(C)]` prefix).
        unsafe { &*(self.vtbl() as *const V).cast::<IUnknownVtbl>() }
    }

    fn query<W>(&self, iid: &Guid) -> Option<Com<W>> {
        let mut out = ptr::null_mut();
        // SAFETY: QueryInterface on a live object; a success hands over one reference.
        let hr = unsafe { (self.unknown().query_interface)(self.this(), iid, &mut out) };
        // SAFETY: on success `out` implements the interface `iid` names, laid out as `W`.
        (hr >= 0).then(|| unsafe { Com::from_raw(out) }).flatten()
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        // SAFETY: releases the one reference this wrapper owns.
        unsafe { (self.unknown().release)(self.this()) };
    }
}

impl Com<BlobVtbl> {
    fn bytes(&self) -> Vec<u8> {
        // SAFETY: a blob's pointer and size describe memory it owns while it is alive.
        unsafe {
            let data = (self.vtbl().get_buffer_pointer)(self.this());
            let size = (self.vtbl().get_buffer_size)(self.this());
            if data.is_null() || size == 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec()
        }
    }
}

type CreateInstance =
    unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> HResult;

/// A loaded `dxcompiler` and one compiler instance.
pub struct Dxc {
    compiler: Com<CompilerVtbl>,
    version: String,
    // Dropped last: the compiler's code lives in the library.
    _library: libloading::Library,
}

impl std::fmt::Debug for Dxc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dxc")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
const LIBRARY: &str = "dxcompiler.dll";
#[cfg(target_os = "macos")]
const LIBRARY: &str = "libdxcompiler.dylib";
#[cfg(not(any(windows, target_os = "macos")))]
const LIBRARY: &str = "libdxcompiler.so";

#[cfg(windows)]
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(pv: *mut c_void);
}

// DXC's Unix headers define CoTaskMemAlloc and CoTaskMemFree as malloc and free.
#[cfg(not(windows))]
unsafe extern "C" {
    #[link_name = "free"]
    fn CoTaskMemFree(pv: *mut c_void);
}

/// The variable naming the `dxcompiler` library (or a directory holding it) to load.
pub const DXC_VARIABLE: &str = "REDSLANG_DXC";

impl Dxc {
    /// Where [`Dxc::load`] looks: only `$REDSLANG_DXC` when it is set; else beside the running
    /// executable and, in debug builds, where the build downloaded DXC.
    pub fn search_paths() -> Vec<PathBuf> {
        if let Some(given) = std::env::var_os(DXC_VARIABLE).filter(|v| !v.is_empty()) {
            return vec![library_path(Path::new(&given))];
        }
        let mut paths = Vec::new();
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
        {
            paths.push(dir.join(LIBRARY));
        }
        // A release binary must not look in the build machine's cache.
        #[cfg(debug_assertions)]
        if let Some(built) = option_env!("REDSLANG_DXCOMPILER") {
            paths.push(PathBuf::from(built));
        }
        paths
    }

    /// Loads `dxcompiler` from the first of [`Dxc::search_paths`] that exists.
    pub fn load() -> Result<Dxc, String> {
        let paths = Self::search_paths();
        match paths.iter().find(|p| p.is_file()) {
            Some(path) => Self::load_from(path),
            None if cfg!(all(target_os = "macos", target_arch = "x86_64")) => Err(format!(
                "no bundled DXC for Intel macOS. Set {DXC_VARIABLE} to your own {LIBRARY} \
                 or run redslangc on a supported host"
            )),
            None => Err(format!(
                "{LIBRARY} not found (looked for {}). Build dxcompiler with scripts/build-dxc.sh \
                 from https://github.com/argon-chat/redslangc and set {DXC_VARIABLE} to its path, \
                 or use a redslangc release on a supported host",
                paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// Loads the `dxcompiler` library at `path`, or in the directory `path`.
    pub fn load_from(path: &Path) -> Result<Dxc, String> {
        let path = library_path(path);
        let fail = |what: &str| format!("{}: {what}", path.display());
        let library = open(&path).map_err(|e| {
            let error = fail(&e.to_string());
            if cfg!(target_os = "linux")
                && ["GLIBC_", "GLIBCXX_", "CXXABI_"]
                    .iter()
                    .any(|v| error.contains(v))
            {
                return format!(
                    "{error}. This library requires a newer glibc or libstdc++. Upgrade the \
                     system runtime or set {DXC_VARIABLE} to a locally built {LIBRARY}"
                );
            }
            error
        })?;
        // SAFETY: `DxcCreateInstance` has this signature in every DXC release.
        let create = unsafe { library.get::<CreateInstance>(b"DxcCreateInstance\0") }
            .map_err(|e| fail(&e.to_string()))?;
        let mut raw = ptr::null_mut();
        // SAFETY: valid GUID pointers and an out pointer; success hands over one reference.
        let hr = unsafe { create(&CLSID_DXC_COMPILER, &IID_IDXC_COMPILER3, &mut raw) };
        // SAFETY: on success `raw` is an IDxcCompiler3.
        let compiler = (hr >= 0)
            .then(|| unsafe { Com::<CompilerVtbl>::from_raw(raw) })
            .flatten()
            .ok_or_else(|| fail(&format!("DxcCreateInstance failed ({:#x})", hr as u32)))?;
        let version = match compiler.query::<VersionInfo2Vtbl>(&IID_IDXC_VERSION_INFO2) {
            Some(info) => version_string(&info),
            None => compiler
                .query::<VersionInfoVtbl>(&IID_IDXC_VERSION_INFO)
                .and_then(|info| major_minor(info.this(), info.vtbl()))
                .unwrap_or_else(|| "unknown".into()),
        };
        Ok(Dxc {
            compiler,
            version,
            _library: library,
        })
    }

    /// `major.minor` and the commit DXC reports, e.g. `1.9 (5133 commits, 3f2a...)`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Compiles HLSL `source` to DXIL with `args` (besides `-E` and `-T`); DXC's message on
    /// failure.
    pub fn compile(
        &self,
        source: &str,
        entry_point: &str,
        profile: &str,
        args: &[&str],
    ) -> Result<Vec<u8>, String> {
        let mut owned = vec![wide("-E"), wide(entry_point), wide("-T"), wide(profile)];
        owned.extend(args.iter().map(|a| wide(a)));
        let pointers: Vec<*const WChar> = owned.iter().map(|a| a.as_ptr()).collect();
        let buffer = DxcBuffer {
            ptr: source.as_ptr().cast(),
            size: source.len(),
            encoding: DXC_CP_UTF8,
        };
        let mut raw = ptr::null_mut();
        // SAFETY: the buffer and argument strings outlive the call; success hands over one
        // reference to an IDxcResult.
        let hr = unsafe {
            (self.compiler.vtbl().compile)(
                self.compiler.this(),
                &buffer,
                pointers.as_ptr(),
                pointers.len() as u32,
                ptr::null_mut(),
                &IID_IDXC_RESULT,
                &mut raw,
            )
        };
        // SAFETY: on success `raw` is an IDxcResult, which starts with IDxcOperationResult.
        let result = (hr >= 0)
            .then(|| unsafe { Com::<OperationResultVtbl>::from_raw(raw) })
            .flatten()
            .ok_or_else(|| format!("DXC Compile failed ({:#x})", hr as u32))?;
        let mut status = 0;
        // SAFETY: a live result and an out pointer.
        let hr = unsafe { (result.vtbl().get_status)(result.this(), &mut status) };
        if hr < 0 {
            return Err(format!("DXC GetStatus failed ({:#x})", hr as u32));
        }
        if status < 0 {
            let mut errors = ptr::null_mut();
            // SAFETY: a live result; the error buffer, if any, is an IDxcBlobEncoding, which
            // starts with IDxcBlob.
            let message = unsafe {
                (result.vtbl().get_error_buffer)(result.this(), &mut errors);
                Com::<BlobVtbl>::from_raw(errors)
            }
            .map(|blob| {
                String::from_utf8_lossy(&blob.bytes())
                    .trim_end_matches('\0')
                    .trim()
                    .to_owned()
            })
            .unwrap_or_default();
            return Err(format!("DXC failed ({:#x}): {message}", status as u32));
        }
        let mut object = ptr::null_mut();
        // SAFETY: a live result; the primary output of a shader compile is the DXIL blob.
        let blob = unsafe {
            let hr = (result.vtbl().get_result)(result.this(), &mut object);
            if hr < 0 {
                return Err(format!("DXC GetResult failed ({:#x})", hr as u32));
            }
            Com::<BlobVtbl>::from_raw(object)
        }
        .ok_or("DXC returned no object")?;
        Ok(blob.bytes())
    }
}

#[cfg(windows)]
fn open(path: &Path) -> Result<libloading::Library, String> {
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
    };
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    // SAFETY: dxcompiler's initialisers have no preconditions. Its imports resolve from its own
    // directory and System32 only, never the current directory or PATH.
    unsafe {
        Library::load_with_flags(
            &path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
    .map(Into::into)
    .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn open(path: &Path) -> Result<libloading::Library, String> {
    // SAFETY: dxcompiler's initialisers have no preconditions.
    unsafe { libloading::Library::new(path) }.map_err(|e| e.to_string())
}

/// `path` itself, or the library inside it when it is a directory.
fn library_path(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join(LIBRARY)
    } else {
        path.to_path_buf()
    }
}

/// `major.minor` from an object implementing IDxcVersionInfo through `vtbl`.
fn major_minor(this: *mut c_void, vtbl: &VersionInfoVtbl) -> Option<String> {
    let (mut major, mut minor) = (0, 0);
    // SAFETY: a live IDxcVersionInfo and out pointers.
    let hr = unsafe { (vtbl.get_version)(this, &mut major, &mut minor) };
    (hr >= 0).then(|| format!("{major}.{minor}"))
}

fn version_string(info: &Com<VersionInfo2Vtbl>) -> String {
    let Some(mut version) = major_minor(info.this(), &info.vtbl().info) else {
        return "unknown".into();
    };
    let (mut commits, mut hash) = (0, ptr::null_mut());
    // SAFETY: a live IDxcVersionInfo2 and out pointers; the hash is a NUL-terminated string the
    // caller frees.
    let hr = unsafe { (info.vtbl().get_commit_info)(info.this(), &mut commits, &mut hash) };
    if hr >= 0 && !hash.is_null() {
        // SAFETY: DXC returned a NUL-terminated string allocated with CoTaskMemAlloc.
        unsafe {
            let text = CStr::from_ptr(hash).to_string_lossy();
            version.push_str(&format!(" ({commits} commits, {text})"));
            CoTaskMemFree(hash.cast());
        }
    }
    version
}

/// `D3DCOMPILE_ENABLE_STRICTNESS`, the one flag wgpu-hal compiles with FXC outside debugging.
pub const FXC_FLAGS: &[&str] = &["D3DCOMPILE_ENABLE_STRICTNESS"];

#[cfg(windows)]
type D3DCompile = unsafe extern "system" fn(
    *const c_void,
    usize,
    *const c_char,
    *const c_void,
    *mut c_void,
    *const c_char,
    *const c_char,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
) -> HResult;

/// Windows' `d3dcompiler_47.dll`, which compiles shader model 5.1 to DXBC.
pub struct Fxc {
    #[cfg(windows)]
    compile: D3DCompile,
    #[cfg(windows)]
    _library: libloading::Library,
}

impl std::fmt::Debug for Fxc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fxc").finish_non_exhaustive()
    }
}

impl Fxc {
    /// Loads `d3dcompiler_47.dll` from System32, the one wgpu-hal loads.
    #[cfg(windows)]
    pub fn load() -> Result<Fxc, String> {
        use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
        // SAFETY: d3dcompiler's initialisers have no preconditions; it loads from System32 only.
        let library: libloading::Library =
            unsafe { Library::load_with_flags("d3dcompiler_47.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|e| format!("d3dcompiler_47.dll: {e}"))?
                .into();
        // SAFETY: `D3DCompile` has this signature in d3dcompiler_47.
        let compile = *unsafe { library.get::<D3DCompile>(b"D3DCompile\0") }
            .map_err(|e| format!("d3dcompiler_47.dll: {e}"))?;
        Ok(Fxc {
            compile,
            _library: library,
        })
    }

    /// FXC is Windows' own.
    #[cfg(not(windows))]
    pub fn load() -> Result<Fxc, String> {
        Err("shader model 5.1 is compiled by FXC, which only Windows has".into())
    }

    /// Compiles HLSL `source` to DXBC with [`FXC_FLAGS`]; FXC's message on failure.
    #[cfg(windows)]
    pub fn compile(
        &self,
        source: &str,
        entry_point: &str,
        profile: &str,
    ) -> Result<Vec<u8>, String> {
        const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 1 << 11;
        let entry = std::ffi::CString::new(entry_point).map_err(|e| e.to_string())?;
        let target = std::ffi::CString::new(profile).map_err(|e| e.to_string())?;
        let (mut code, mut errors) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: the source and the strings outlive the call; each non-null out pointer is an
        // ID3DBlob reference handed over to us.
        let hr = unsafe {
            (self.compile)(
                source.as_ptr().cast(),
                source.len(),
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                entry.as_ptr(),
                target.as_ptr(),
                D3DCOMPILE_ENABLE_STRICTNESS,
                0,
                &mut code,
                &mut errors,
            )
        };
        // SAFETY: ID3DBlob has IDxcBlob's layout: IUnknown, GetBufferPointer, GetBufferSize.
        let (code, errors) = unsafe {
            (
                Com::<BlobVtbl>::from_raw(code),
                Com::<BlobVtbl>::from_raw(errors),
            )
        };
        if hr < 0 {
            let message = errors
                .map(|blob| {
                    String::from_utf8_lossy(&blob.bytes())
                        .trim_end_matches('\0')
                        .trim()
                        .to_owned()
                })
                .unwrap_or_default();
            return Err(format!("FXC failed ({:#x}): {message}", hr as u32));
        }
        Ok(code.ok_or("FXC returned no code")?.bytes())
    }

    /// Never reached: [`Fxc::load`] fails off Windows.
    #[cfg(not(windows))]
    pub fn compile(&self, _: &str, _: &str, _: &str) -> Result<Vec<u8>, String> {
        unreachable!("Fxc::load fails off Windows")
    }
}
