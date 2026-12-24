use std::{
    env,
    ffi::c_void,
    fs,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::OnceLock,
};

const LOADER_DLL: &[u8] = include_bytes!("../assets/WebView2Loader.dll");
const E_FAIL: i32 = 0x8000_4005u32 as i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
}

fn ensure_dll_path() -> Option<PathBuf> {
    let base = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Relay");
    fs::create_dir_all(&base).ok()?;
    let path = base.join("WebView2Loader.dll");
    let up_to_date = fs::read(&path)
        .map(|existing| existing == LOADER_DLL)
        .unwrap_or(false);
    if !up_to_date {
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&tmp, LOADER_DLL).ok()?;
        let _ = fs::rename(&tmp, &path).or_else(|_| {
            // Another instance may have just written the exact same file.
            if fs::read(&path).map(|b| b == LOADER_DLL).unwrap_or(false) {
                let _ = fs::remove_file(&tmp);
                Ok(())
            } else {
                fs::remove_file(&path).and_then(|_| fs::rename(&tmp, &path))
            }
        });
    }
    Some(path)
}

fn module() -> *mut c_void {
    static HANDLE: OnceLock<usize> = OnceLock::new();
    *HANDLE.get_or_init(|| {
        let Some(path) = ensure_dll_path() else {
            return 0;
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        unsafe { LoadLibraryW(wide.as_ptr()) as usize }
    }) as *mut c_void
}

fn proc_addr(name: &[u8]) -> Option<*const c_void> {
    let h = module();
    if h.is_null() {
        return None;
    }
    let p = unsafe { GetProcAddress(h, name.as_ptr()) };
    if p.is_null() { None } else { Some(p) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CompareBrowserVersions(
    version1: *const u16,
    version2: *const u16,
    result: *mut i32,
) -> i32 {
    type Fn = unsafe extern "system" fn(*const u16, *const u16, *mut i32) -> i32;
    let Some(p) = proc_addr(b"CompareBrowserVersions\0") else {
        return E_FAIL;
    };
    unsafe { std::mem::transmute::<*const c_void, Fn>(p)(version1, version2, result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateCoreWebView2Environment(
    environment_created_handler: *mut c_void,
) -> i32 {
    type Fn = unsafe extern "system" fn(*mut c_void) -> i32;
    let Some(p) = proc_addr(b"CreateCoreWebView2Environment\0") else {
        return E_FAIL;
    };
    unsafe { std::mem::transmute::<*const c_void, Fn>(p)(environment_created_handler) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateCoreWebView2EnvironmentWithOptions(
    browser_executable_folder: *const u16,
    user_data_folder: *const u16,
    environment_options: *mut c_void,
    environment_created_handler: *mut c_void,
) -> i32 {
    type Fn = unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32;
    let Some(p) = proc_addr(b"CreateCoreWebView2EnvironmentWithOptions\0") else {
        return E_FAIL;
    };
    unsafe {
        std::mem::transmute::<*const c_void, Fn>(p)(
            browser_executable_folder,
            user_data_folder,
            environment_options,
            environment_created_handler,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionString(
    browser_executable_folder: *const u16,
    version_info: *mut *mut u16,
) -> i32 {
    type Fn = unsafe extern "system" fn(*const u16, *mut *mut u16) -> i32;
    let Some(p) = proc_addr(b"GetAvailableCoreWebView2BrowserVersionString\0") else {
        return E_FAIL;
    };
    unsafe {
        std::mem::transmute::<*const c_void, Fn>(p)(browser_executable_folder, version_info)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionStringWithOptions(
    browser_executable_folder: *const u16,
    environment_options: *mut c_void,
    version_info: *mut *mut u16,
) -> i32 {
    type Fn = unsafe extern "system" fn(*const u16, *mut c_void, *mut *mut u16) -> i32;
    let Some(p) = proc_addr(b"GetAvailableCoreWebView2BrowserVersionStringWithOptions\0") else {
        return E_FAIL;
    };
    unsafe {
        std::mem::transmute::<*const c_void, Fn>(p)(
            browser_executable_folder,
            environment_options,
            version_info,
        )
    }
}
