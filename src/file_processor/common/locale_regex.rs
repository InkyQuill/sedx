use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::Mutex;

use anyhow::{Result, bail, ensure};

static COMPILE_LOCK: Mutex<()> = Mutex::new(());

#[link(name = "sedx_locale_regex", kind = "static")]
unsafe extern "C" {
    fn sedx_multibyte_locale() -> i32;

    fn sedx_character_width(input: *const u8, len: usize, state: *mut libc::mbstate_t) -> usize;

    fn sedx_case_character(
        input: *const u8,
        len: usize,
        upper: i32,
        output: *mut u8,
        written: *mut usize,
    ) -> usize;

    fn sedx_compile(
        regex: *mut libc::regex_t,
        pattern: *const libc::c_char,
        len: libc::size_t,
        extended: i32,
        insensitive: i32,
        multiline: i32,
        groups: *mut usize,
        out_of_memory: *mut libc::c_int,
    ) -> *const libc::c_char;
}

#[derive(Debug)]
pub(super) struct CompileMemoryExhausted;

impl std::fmt::Display for CompileMemoryExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Memory exhausted during native regex compilation")
    }
}

impl std::error::Error for CompileMemoryExhausted {}

pub(super) struct LocaleRegex {
    regex: libc::regex_t,
    locale: Locale,
    pub(super) groups: usize,
}

impl LocaleRegex {
    pub(super) fn new(
        pattern: &[u8],
        extended: bool,
        insensitive: bool,
        multiline: bool,
    ) -> Result<Self> {
        let mut groups = 0;
        let mut out_of_memory = 0;
        let locale = Locale::from_environment()?;
        let mut regex = MaybeUninit::uninit();
        let error = locale.with_active(|| {
            // The GNU compiler uses a process-wide syntax setting. Keep our
            // calls serialized until the shim restores the previous value.
            let _guard = COMPILE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // SAFETY: the shim initializes regex storage and reads exactly
            // pattern.len() bytes. The diagnostic, if any, is a static string.
            unsafe {
                sedx_compile(
                    regex.as_mut_ptr(),
                    pattern.as_ptr().cast(),
                    pattern.len(),
                    extended.into(),
                    insensitive.into(),
                    multiline.into(),
                    &mut groups,
                    &mut out_of_memory,
                )
            }
        })?;
        if out_of_memory != 0 {
            return Err(CompileMemoryExhausted.into());
        }
        if !error.is_null() {
            // SAFETY: glibc returns a NUL-terminated diagnostic.
            let message = unsafe { CStr::from_ptr(error) };
            bail!("{}", message.to_string_lossy());
        }
        // SAFETY: the compiler reported success.
        let regex = unsafe { regex.assume_init() };
        Ok(Self {
            regex,
            locale,
            groups,
        })
    }

    pub(super) fn append_case(
        &self,
        output: &mut String,
        mut input: &[u8],
        mut first: Option<bool>,
        rest: Option<bool>,
    ) -> Result<()> {
        self.locale.with_active(|| {
            while let (Some(upper), false) = (first.take().or(rest), input.is_empty()) {
                let mut buffer = [0; 64];
                let mut written = 0;
                // SAFETY: input is nonempty and the shim bounds its reads by
                // input.len(). Its writes fit the 64-byte buffer or stop on error.
                let consumed = unsafe {
                    sedx_case_character(
                        input.as_ptr(),
                        input.len(),
                        upper.into(),
                        buffer.as_mut_ptr(),
                        &mut written,
                    )
                };
                if consumed == 0 {
                    break;
                }
                output.extend(buffer[..written].iter().copied().map(char::from));
                input = &input[consumed..];
            }
            output.extend(input.iter().copied().map(char::from));
        })
    }

    pub(super) fn search(
        &self,
        bytes: &mut Vec<u8>,
        offset: usize,
    ) -> Result<Option<super::sed_regex::Captures>> {
        let mut bounds = [libc::regmatch_t {
            rm_so: -1,
            rm_eo: -1,
        }; 10];
        bounds[0].rm_so = offset.try_into()?;
        bounds[0].rm_eo = bytes.len().try_into()?;
        bytes.push(0);
        let code = self.locale.with_active(|| {
            // SAFETY: the buffer has accessible NUL termination. REG_STARTEND limits
            // matching to the original bytes, including embedded NUL. The ten entries
            // hold the match and sed's groups 1..9.
            unsafe {
                libc::regexec(
                    &self.regex,
                    bytes.as_ptr().cast(),
                    bounds.len(),
                    bounds.as_mut_ptr(),
                    libc::REG_STARTEND,
                )
            }
        });
        bytes.pop();
        let code = code?;
        if code == libc::REG_NOMATCH {
            return Ok(None);
        }
        ensure!(code == 0, "regex search failed (code {code})");
        Ok(Some(bounds.map(|m| {
            (m.rm_so >= 0).then_some(m.rm_so as usize..m.rm_eo as usize)
        })))
    }
}

impl Drop for LocaleRegex {
    fn drop(&mut self) {
        // SAFETY: the regex was initialized by the compiler and has a single owner.
        unsafe { libc::regfree(&mut self.regex) };
    }
}

pub(crate) fn multibyte_locale() -> bool {
    // SAFETY: this reads the current thread locale and takes no pointers.
    unsafe { sedx_multibyte_locale() != 0 }
}

pub(crate) fn character_widths() -> impl FnMut(&[u8]) -> usize {
    // SAFETY: zero initializes mbstate_t to its initial conversion state.
    let mut state = unsafe { std::mem::zeroed() };
    move |input| {
        // SAFETY: the shim reads at most input.len() bytes and updates the
        // conversion state owned by this iterator. The caller activates the locale.
        unsafe { sedx_character_width(input.as_ptr(), input.len(), &mut state) }
    }
}

pub(crate) struct Locale(libc::locale_t);

impl Locale {
    pub(crate) fn from_environment() -> Result<Self> {
        // GNU sed starts in C and keeps it if setlocale(LC_ALL, "") fails.
        Self::new(c"")
            .or_else(|| Self::new(c"C"))
            .ok_or_else(|| anyhow::anyhow!("unable to load the regex locale"))
    }

    fn new(name: &CStr) -> Option<Self> {
        // SAFETY: name is NUL-terminated. A null base requests a new locale.
        let locale = unsafe { libc::newlocale(libc::LC_ALL_MASK, name.as_ptr(), ptr::null_mut()) };
        (!locale.is_null()).then(|| Self(locale))
    }

    pub(crate) fn with_active<T>(&self, operation: impl FnOnce() -> T) -> Result<T> {
        // SAFETY: self owns a live locale. uselocale only changes this thread.
        let previous = unsafe { libc::uselocale(self.0) };
        ensure!(!previous.is_null(), "unable to activate the regex locale");
        let _restore = RestoreLocale(previous);
        Ok(operation())
    }
}

impl Drop for Locale {
    fn drop(&mut self) {
        // SAFETY: with_active restores the previous locale before this one is freed.
        unsafe { libc::freelocale(self.0) };
    }
}

struct RestoreLocale(libc::locale_t);

impl Drop for RestoreLocale {
    fn drop(&mut self) {
        // SAFETY: the previous locale remains live for the duration of with_active.
        unsafe { libc::uselocale(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_restores_input_after_matching_at_allocation_boundary() {
        let regex = LocaleRegex::new(b"a", true, false, false).unwrap();
        let mut input = b"a".to_vec();
        let captures = regex.search(&mut input, 0).unwrap().unwrap();
        assert_eq!((captures[0].clone(), input), (Some(0..1), b"a".to_vec()));
    }

    #[test]
    fn search_preserves_embedded_nul_and_empty_input_boundaries() {
        let regex = LocaleRegex::new(b"b", true, false, false).unwrap();
        let mut input = b"a\0b".to_vec();
        let captures = regex.search(&mut input, 0).unwrap().unwrap();
        assert_eq!((captures[0].clone(), input), (Some(2..3), b"a\0b".to_vec()));

        let regex = LocaleRegex::new(b"", true, false, false).unwrap();
        let mut input = Vec::new();
        let captures = regex.search(&mut input, 0).unwrap().unwrap();
        assert_eq!((captures[0].clone(), input), (Some(0..0), Vec::new()));
    }
}
