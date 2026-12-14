//! Acceso mínimo a la API C de OpenVINO (openvino_c.dll) con libloading.
//! Solo lo necesario: crear core, cargar el .xml/.bin, compilar en el
//! dispositivo pedido (CPU, GPU, NPU o AUTO), llenar la entrada, inferir y
//! leer la salida.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};

pub type Handle = *mut c_void;

#[repr(C)]
pub struct OvShape {
    pub rank: i64,
    pub dims: *mut i64,
}

#[repr(C)]
struct OvDevices {
    devices: *mut *mut c_char,
    size: usize,
}

type CompileFn = unsafe extern "C" fn(Handle, Handle, *const c_char, usize, *mut Handle, ...) -> i32;

pub struct OpenVino {
    _lib: libloading::Library,
    core: Handle,
    model: Handle,
    compiled: Handle,
    pub request: Handle,
    /// Dispositivo en el que quedó compilado el modelo.
    pub device: String,
    /// Dispositivos que OpenVINO encontró en esta máquina.
    pub available: Vec<String>,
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

fn ok(code: i32, what: &str) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("OpenVINO: {what} falló con código {code}"))
    }
}

/// Opciones de compilación. Todas opcionales.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Hilos de CPU por inferencia (0 = lo decide OpenVINO). Bajarlo deja CPU
    /// libre para ffmpeg y la ventana, y evita picos.
    pub cpu_threads: usize,
    /// Carpeta de caché del modelo compilado (acelera el arranque en GPU/NPU).
    pub cache_dir: Option<String>,
}

impl OpenVino {
    /// `dll_dir` contiene openvino_c.dll y sus plugins. Corta el programa si falla.
    pub fn load(dll_dir: &str, xml: &str, bin: &str, device: &str) -> OpenVino {
        OpenVino::try_load(dll_dir, xml, bin, device, &Options::default()).unwrap_or_else(|e| panic!("{e}"))
    }

    /// Igual que `load`, pero devuelve el error en vez de cortar el programa.
    pub fn try_load(dll_dir: &str, xml: &str, bin: &str, device: &str, opts: &Options) -> Result<OpenVino, String> {
        unsafe {
            let path_actual = std::env::var("PATH").unwrap_or_default();
            if !path_actual.split(';').any(|p| p == dll_dir) {
                std::env::set_var("PATH", format!("{dll_dir};{path_actual}"));
            }
            let path = format!("{}/openvino_c.dll", dll_dir);
            let lib = libloading::Library::new(&path).map_err(|e| format!("no se pudo cargar {path}: {e}"))?;

            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let s: libloading::Symbol<$ty> =
                        lib.get($name.as_bytes()).map_err(|e| format!("falta {} en openvino_c.dll: {e}", $name))?;
                    *s
                }};
            }

            let ov_core_create: unsafe extern "C" fn(*mut Handle) -> i32 = sym!("ov_core_create", _);
            let ov_core_read_model: unsafe extern "C" fn(Handle, *const c_char, *const c_char, *mut Handle) -> i32 =
                sym!("ov_core_read_model", _);
            let ov_core_compile_model: CompileFn = sym!("ov_core_compile_model", _);
            let ov_compiled_model_create_infer_request: unsafe extern "C" fn(Handle, *mut Handle) -> i32 =
                sym!("ov_compiled_model_create_infer_request", _);
            let f_model_free: unsafe extern "C" fn(Handle) = sym!("ov_model_free", _);
            let f_core_free: unsafe extern "C" fn(Handle) = sym!("ov_core_free", _);
            let f_compiled_free: unsafe extern "C" fn(Handle) = sym!("ov_compiled_model_free", _);

            let mut core: Handle = std::ptr::null_mut();
            ok(ov_core_create(&mut core), "ov_core_create")?;
            let available = devices_of(&lib, core);

            let mut model: Handle = std::ptr::null_mut();
            let xml_c = CString::new(xml).map_err(|e| e.to_string())?;
            let bin_c = CString::new(bin).map_err(|e| e.to_string())?;
            if let Err(e) = ok(ov_core_read_model(core, xml_c.as_ptr(), bin_c.as_ptr(), &mut model), "ov_core_read_model") {
                f_core_free(core);
                return Err(e);
            }

            let mut compiled: Handle = std::ptr::null_mut();
            let device_up = device.trim().to_ascii_uppercase();
            let device_up = if device_up.is_empty() { "CPU".to_string() } else { device_up };
            let dev = CString::new(device_up.clone()).map_err(|e| e.to_string())?;
            // Propiedades clave/valor. La API es variádica: se pasan de a pares.
            let k_hint = CString::new("PERFORMANCE_HINT").unwrap();
            let v_hint = CString::new("LATENCY").unwrap();
            let k_threads = CString::new("INFERENCE_NUM_THREADS").unwrap();
            let v_threads = CString::new(opts.cpu_threads.to_string()).unwrap();
            let k_cache = CString::new("CACHE_DIR").unwrap();
            let v_cache = CString::new(opts.cache_dir.clone().unwrap_or_default()).unwrap_or_default();
            let usa_cpu = device_up == "CPU";
            let hilos = usa_cpu && opts.cpu_threads > 0;
            let cache = !usa_cpu && opts.cache_dir.is_some();
            let code = match (hilos, cache) {
                (true, _) => ov_core_compile_model(
                    core, model, dev.as_ptr(), 4, &mut compiled,
                    k_hint.as_ptr(), v_hint.as_ptr(), k_threads.as_ptr(), v_threads.as_ptr(),
                ),
                (false, true) => ov_core_compile_model(
                    core, model, dev.as_ptr(), 4, &mut compiled,
                    k_hint.as_ptr(), v_hint.as_ptr(), k_cache.as_ptr(), v_cache.as_ptr(),
                ),
                (false, false) => ov_core_compile_model(
                    core, model, dev.as_ptr(), 2, &mut compiled, k_hint.as_ptr(), v_hint.as_ptr(),
                ),
            };
            if let Err(e) = ok(code, &format!("compilar en {device_up}")) {
                f_model_free(model);
                f_core_free(core);
                return Err(e);
            }

            let mut request: Handle = std::ptr::null_mut();
            if let Err(e) = ok(
                ov_compiled_model_create_infer_request(compiled, &mut request),
                "ov_compiled_model_create_infer_request",
            ) {
                f_compiled_free(compiled);
                f_model_free(model);
                f_core_free(core);
                return Err(e);
            }

            Ok(OpenVino {
                f_get_input: sym!("ov_infer_request_get_input_tensor", _),
                f_get_output: sym!("ov_infer_request_get_output_tensor", _),
                f_tensor_data: sym!("ov_tensor_data", _),
                f_get_shape: sym!("ov_tensor_get_shape", _),
                f_infer: sym!("ov_infer_request_infer", _),
                f_tensor_free: sym!("ov_tensor_free", _),
                f_shape_free: sym!("ov_shape_free", _),
                f_request_free: sym!("ov_infer_request_free", _),
                f_compiled_free,
                f_model_free,
                f_core_free,
                _lib: lib,
                core,
                model,
                compiled,
                request,
                device: device_up,
                available,
            })
        }
    }

    /// Prueba el dispositivo pedido y, si falla, sigue con CPU.
    /// Devuelve el motor y, si hubo que cambiar, el motivo.
    pub fn load_with_fallback(
        dll_dir: &str,
        xml: &str,
        bin: &str,
        device: &str,
        opts: &Options,
    ) -> Result<(OpenVino, Option<String>), String> {
        let pedido = device.trim().to_ascii_uppercase();
        if pedido.is_empty() || pedido == "CPU" {
            return OpenVino::try_load(dll_dir, xml, bin, "CPU", opts).map(|o| (o, None));
        }
        match OpenVino::try_load(dll_dir, xml, bin, &pedido, opts) {
            Ok(o) => Ok((o, None)),
            Err(e) => OpenVino::try_load(dll_dir, xml, bin, "CPU", opts)
                .map(|o| (o, Some(format!("{pedido} no disponible ({e}); uso CPU")))),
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
            (self.f_tensor_free)(t);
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
            // El tensor pertenece al pedido de inferencia: liberar el envoltorio
            // no borra los datos y evita una pérdida de memoria por cuadro.
            (self.f_tensor_free)(t);
            let data = data as *const f32;
            (dims, data)
        }
    }
}

/// Lista de dispositivos que ve OpenVINO (CPU, GPU, NPU...).
unsafe fn devices_of(lib: &libloading::Library, core: Handle) -> Vec<String> {
    type GetDevices = unsafe extern "C" fn(Handle, *mut OvDevices) -> i32;
    type FreeDevices = unsafe extern "C" fn(*mut OvDevices);
    let (Ok(get), Ok(free)) = (
        lib.get::<GetDevices>(b"ov_core_get_available_devices"),
        lib.get::<FreeDevices>(b"ov_available_devices_free"),
    ) else {
        return Vec::new();
    };
    let mut list = OvDevices { devices: std::ptr::null_mut(), size: 0 };
    if get(core, &mut list) != 0 || list.devices.is_null() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(list.size);
    for i in 0..list.size {
        let p = *list.devices.add(i);
        if !p.is_null() {
            out.push(CStr::from_ptr(p).to_string_lossy().to_string());
        }
    }
    free(&mut list);
    out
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
