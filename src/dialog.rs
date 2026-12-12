//! Diálogo nativo de Windows para elegir un video (sin dependencias extra).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};

#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: *mut core::ffi::c_void,
    h_instance: *mut core::ffi::c_void,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *const u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *const u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: usize,
    lpfn_hook: *mut core::ffi::c_void,
    lp_template_name: *const u16,
    pv_reserved: *mut core::ffi::c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv: *mut core::ffi::c_void, flags: u32) -> i32;
    fn CoUninitialize();
}


fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Devuelve la ruta elegida, o None si el usuario cancela.
pub fn elegir_video() -> Option<String> {
    let mut file = vec![0u16; 1024];
    let filter = wide("Videos (*.mp4;*.mkv;*.avi;*.mov;*.ts)\0*.mp4;*.mkv;*.avi;*.mov;*.ts\0Todos los archivos\0*.*\0\0");
    let title = wide("Elegi un video");
    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: std::ptr::null_mut(),
        h_instance: std::ptr::null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: std::ptr::null(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: file.as_mut_ptr(),
        n_max_file: file.len() as u32,
        lpstr_file_title: std::ptr::null(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title.as_ptr(),
        flags: 0x0000_1000 | 0x0000_0008 | 0x0000_0800, // FILEMUSTEXIST | PATHMUSTEXIST | EXPLORER
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: std::ptr::null(),
        l_cust_data: 0,
        lpfn_hook: std::ptr::null_mut(),
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };
    // El dialogo de Windows usa COM: hay que inicializarlo en este hilo.
    let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), 2) };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if hr == 0 || hr == 1 {
        unsafe { CoUninitialize() };
    }
    if ok == 0 {
        return None;
    }
    let len = file.iter().position(|c| *c == 0).unwrap_or(file.len());
    let s = OsString::from_wide(&file[..len]);
    Some(s.to_string_lossy().to_string())
}
