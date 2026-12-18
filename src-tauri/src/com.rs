//! Small helpers for WebView2's COM string out-parameters.

use windows_core::PWSTR;

/// Copies a `u16` string out of WebView2 and frees the COM memory.
///
/// # Safety
/// `ptr` must be a string WebView2 allocated with `CoTaskMemAlloc`.
pub unsafe fn take(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let ptr = ptr.as_ptr();
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr as _));
        text
    }
}

/// Calls a WebView2 getter that fills a `PWSTR` and returns its text.
pub fn get(f: impl FnOnce(*mut PWSTR) -> windows_core::Result<()>) -> String {
    let mut ptr = PWSTR::null();
    if f(&mut ptr).is_ok() {
        unsafe { take(ptr) }
    } else {
        String::new()
    }
}
