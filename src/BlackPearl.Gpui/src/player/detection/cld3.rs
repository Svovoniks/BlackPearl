//! Panlingo.LanguageIdentification.CLD3.Native 0.8.1. Keep this layout and the
//! x64 package hashes in sync with Native/src/binding.h in Panlingo 818f626.
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, c_char, c_void},
    path::Path,
    sync::OnceLock,
};

#[repr(C)]
struct Prediction {
    language: *const c_char,
    probability: f64,
    reliable: u8,
    proportion: f64,
}

struct Api {
    _library: libloading::Library,
    create: unsafe extern "C" fn(i32, i32) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    find: unsafe extern "C" fn(*mut c_void, *const c_char, usize, i32, *mut i32) -> *mut Prediction,
    release: unsafe extern "C" fn(*mut Prediction, i32),
}

impl Api {
    fn load(file: &Path) -> Option<Self> {
        let expected = if cfg!(windows) {
            "5ac455cf56b3c1a02018e58ff3b49e05371fac622ce4b4fc91177efed717f742"
        } else {
            "6173b8fb6501ee0bbac4db8f09ea5b61f28a37c5c69d85b89ab3665a5cf67cc5"
        };
        let bytes = std::fs::read(file).ok()?;
        if format!("{:x}", Sha256::digest(bytes)) != expected {
            return None;
        }
        // SAFETY: The pinned x64 library exports the C ABI above. It stays
        // loaded for the lifetime of every function pointer and detector.
        unsafe {
            let library = libloading::Library::new(file).ok()?;
            Some(Self {
                create: *library.get(b"create_cld3\0").ok()?,
                destroy: *library.get(b"destroy_cld3\0").ok()?,
                find: *library.get(b"cld3_find_languages\0").ok()?,
                release: *library.get(b"cld3_destroy_prediction_result\0").ok()?,
                _library: library,
            })
        }
    }
}

pub(super) struct Detector {
    api: &'static Api,
    id: *mut c_void,
}
impl Detector {
    pub(super) fn open() -> Option<Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        let api = API
            .get_or_init(|| {
                let file = if cfg!(windows) {
                    "libcld3.dll"
                } else {
                    "libcld3.so"
                };
                let exe = std::env::current_exe().ok()?;
                #[cfg(test)]
                if let Some(path) = std::env::var_os("BLACKPEARL_TEST_CLD3") {
                    return Api::load(Path::new(&path));
                }
                Api::load(&exe.with_file_name(file))
            })
            .as_ref()?;
        // SAFETY: Valid limits in bytes; the returned instance is owned by
        // this detector, used only on its detection thread, and freed on drop.
        let id = unsafe { (api.create)(0, 1000) };
        (!id.is_null()).then(|| Self { api, id })
    }

    pub(super) fn predict(&mut self, text: &str, confidence: f64) -> Option<&'static str> {
        let mut count = 0;
        // SAFETY: The native function takes an explicit UTF-8 byte length
        // and returns an allocation of at most three predictions.
        let ptr =
            unsafe { (self.api.find)(self.id, text.as_ptr().cast(), text.len(), 3, &mut count) };
        if ptr.is_null() {
            return None;
        }
        let result = if (1..=3).contains(&count) {
            // SAFETY: Predictions and their NUL-terminated language codes
            // remain live until release. Only a normalized static code escapes.
            let predictions = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
            predictions
                .iter()
                .reduce(|best, next| {
                    if next.proportion > best.proportion {
                        next
                    } else {
                        best
                    }
                })
                .filter(|p| {
                    p.reliable != 0
                        && p.probability >= confidence
                        && p.proportion >= 0.5
                        && !p.language.is_null()
                })
                .and_then(|p| unsafe { CStr::from_ptr(p.language) }.to_str().ok())
                .and_then(code)
        } else {
            None
        };
        // SAFETY: This is the exact pointer and element count returned by find.
        unsafe { (self.api.release)(ptr, count) };
        result
    }
}
impl Drop for Detector {
    fn drop(&mut self) {
        // SAFETY: We own this instance, and all results have already been released.
        unsafe { (self.api.destroy)(self.id) };
    }
}
fn code(language: &str) -> Option<&'static str> {
    let normalized = language.to_ascii_lowercase();
    super::language(match normalized.as_str() {
        "iw" => "he",
        "ji" => "yi",
        "in" => "id",
        "jw" => "jv",
        "und" | "unknown" | "" => return None,
        value if value.ends_with("-latn") => return None,
        value => value,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excludes_romanized_text_and_maps_legacy_codes() {
        assert_eq!(code("ja-Latn"), None);
        assert_eq!(code("iw"), Some("he"));
        assert_eq!(code("in"), Some("id"));
        assert_eq!(code("und"), None);
    }
    #[test]
    #[ignore = "requires the pinned Panlingo native library"]
    fn native_mixed_script_uses_dialogue_instead_of_credits() {
        let mut detector =
            Detector::open().expect("Set BLACKPEARL_TEST_CLD3 to the pinned library");
        let sample=format!("Subtitles by Team Moonlight\n{}","Когда наступило утро, мы вышли из дома и пошли по тропинке к реке. Мой брат был очень рад, что нам удалось добраться до этого красивого места. ".repeat(3));
        assert_eq!(detector.predict(&sample, 0.7), Some("ru"));
        assert_eq!(super::super::identify(&sample), Some("ru"));
    }
}
