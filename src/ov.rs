//! Acceso mínimo a la API C de OpenVINO (openvino_c.dll) con libloading.
//! Solo lo necesario para el spike: crear core, cargar el .xml/.bin, compilar,
//! llenar el tensor de entrada, inferir y leer el tensor de salida.

use std::os::raw::{c_char, c_void};

pub type Handle = *mut c_void;

#[repr(C)]
pub struct OvShape {
    pub rank: i64,
    pub dims: *mut i64,
}

pub struct OpenVino {
    _lib: libloading::Library,
    core: Handle,
    model: Handle,
    compiled: Handle,
    pub request: Handle,
    f_get_input: unsafe extern "C" fn(Handle, *mut Handle) -> i32,
    f_get_output: unsafe extern "C" fn(Handle, *mut Handle) -> i32,
    f_tensor_data: unsafe extern "C" fn(Handle, *mut *mut c_void) -> i32,
    f_get_shape: unsafe extern "C" fn(Handle, *mut OvShape) -> i32,
    f_infer: unsafe extern "C" fn(Handle) -> i32,
    f_tensor_free: unsafe extern "C" fn(Handle),
    f_shape_free: unsafe extern "C" fn(*mut OvShape),
    f_request_free: unsafe extern "C" fn(Handle),
    f_compiled_free: unsafe extern "C" fn(Handle),
    f_model_free: unsafe extern "C" fn(Handle),
    f_core_free: unsafe extern "C" fn(Handle),
}

fn ck(code: i32, what: &str) {
    if code != 0 {
        panic!("OpenVINO: {what} falló con código {code}");
    }
}

impl OpenVino {
    /// `dll_dir` contiene openvino_c.dll y sus plugins.
    pub fn load(dll_dir: &str, xml: &str, bin: &str, device: &str) -> OpenVino {
        unsafe {
            std::env::set_var("PATH", format!("{};{}", dll_dir, std::env::var("PATH").unwrap_or_default()));
            let path = format!("{}/openvino_c.dll", dll_dir);
            let lib = libloading::Library::new(&path)
                .unwrap_or_else(|e| panic!("no se pudo cargar {path}: {e}"));

            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let s: libloading::Symbol<$ty> = lib.get($name.as_bytes()).expect($name);
                    *s
                }};
            }

            let ov_core_create: unsafe extern "C" fn(*mut Handle) -> i32 = sym!("ov_core_create", _);
            let ov_core_read_model: unsafe extern "C" fn(Handle, *const c_char, *const c_char, *mut Handle) -> i32 =
                sym!("ov_core_read_model", _);
            let ov_core_compile_model: unsafe extern "C" fn(Handle, Handle, *const c_char, usize, *mut Handle) -> i32 =
                sym!("ov_core_compile_model", _);
            let ov_compiled_model_create_infer_request: unsafe extern "C" fn(Handle, *mut Handle) -> i32 =
                sym!("ov_compiled_model_create_infer_request", _);

            let mut core: Handle = std::ptr::null_mut();
            ck(ov_core_create(&mut core), "ov_core_create");

            let mut model: Handle = std::ptr::null_mut();
            let xml_c = std::ffi::CString::new(xml).unwrap();
            let bin_c = std::ffi::CString::new(bin).unwrap();
            ck(ov_core_read_model(core, xml_c.as_ptr(), bin_c.as_ptr(), &mut model), "ov_core_read_model");

            let mut compiled: Handle = std::ptr::null_mut();
            let dev = std::ffi::CString::new(device).unwrap();
            ck(ov_core_compile_model(core, model, dev.as_ptr(), 0, &mut compiled), "ov_core_compile_model");

            let mut request: Handle = std::ptr::null_mut();
            ck(
                ov_compiled_model_create_infer_request(compiled, &mut request),
                "ov_compiled_model_create_infer_request",
            );

            OpenVino {
                f_get_input: sym!("ov_infer_request_get_input_tensor", _),
                f_get_output: sym!("ov_infer_request_get_output_tensor", _),
                f_tensor_data: sym!("ov_tensor_data", _),
                f_get_shape: sym!("ov_tensor_get_shape", _),
                f_infer: sym!("ov_infer_request_infer", _),
                f_tensor_free: sym!("ov_tensor_free", _),
                f_shape_free: sym!("ov_shape_free", _),
                f_request_free: sym!("ov_infer_request_free", _),
                f_compiled_free: sym!("ov_compiled_model_free", _),
                f_model_free: sym!("ov_model_free", _),
                f_core_free: sym!("ov_core_free", _),
                _lib: lib,
                core,
                model,
                compiled,
                request,
            }
        }
    }

    unsafe fn tensor_ptr(&self, getter: unsafe extern "C" fn(Handle, *mut Handle) -> i32) -> Handle {
        let mut t: Handle = std::ptr::null_mut();
        ck(getter(self.request, &mut t), "get tensor");
        t
    }

    pub fn input_ptr(&self) -> *mut f32 {
        unsafe {
            let t = self.tensor_ptr(self.f_get_input);
            let mut p: *mut c_void = std::ptr::null_mut();
            ck((self.f_tensor_data)(t, &mut p), "ov_tensor_data(entrada)");
            p as *mut f32
        }
    }

    /// Ejecuta la inferencia y devuelve la forma de la salida y un puntero a sus datos.
    pub fn infer(&self) -> (Vec<i64>, *const f32) {
        unsafe {
            ck((self.f_infer)(self.request), "ov_infer_request_infer");
            let t = self.tensor_ptr(self.f_get_output);
            let mut shape = OvShape { rank: 0, dims: std::ptr::null_mut() };
            ck((self.f_get_shape)(t, &mut shape), "ov_tensor_get_shape");
            let dims: Vec<i64> = if shape.dims.is_null() || shape.rank <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(shape.dims, shape.rank as usize).to_vec()
            };
            (self.f_shape_free)(&mut shape);
            let mut data: *mut c_void = std::ptr::null_mut();
            ck((self.f_tensor_data)(t, &mut data), "ov_tensor_data(salida)");
            let data = data as *const f32;
            (dims, data)
        }
    }
}

impl Drop for OpenVino {
    fn drop(&mut self) {
        unsafe {
            (self.f_request_free)(self.request);
            (self.f_compiled_free)(self.compiled);
            (self.f_model_free)(self.model);
            (self.f_core_free)(self.core);
        }
    }
}

// Los punteros de OpenVINO se usan desde un solo hilo; permitimos mover el objeto a otro hilo.
unsafe impl Send for OpenVino {}
