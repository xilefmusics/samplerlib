pub mod algorithms;
#[cfg(feature = "sampler")]
pub mod cuebank;
#[cfg(feature = "sampler")]
pub mod devices {
    pub use crate::sampler::AudioDevice;
}
#[cfg(any(feature = "sampler", feature = "bin", feature = "audio-reader"))]
pub mod sample;
#[cfg(all(
    feature = "process-voice-cue",
    not(any(feature = "sampler", feature = "bin", feature = "audio-reader"))
))]
mod sample;
#[cfg(feature = "sampler")]
pub mod sampler;

#[cfg(all(feature = "wasm", target_arch = "wasm32", target_os = "unknown"))]
#[no_mangle]
extern "C" fn samplerlib_wasm_alloc(size: usize) -> *mut u8 {
    let Some(allocation_size) = size.checked_add(16) else {
        return std::ptr::null_mut();
    };
    let Ok(layout) = std::alloc::Layout::from_size_align(allocation_size, 16) else {
        return std::ptr::null_mut();
    };
    let base = unsafe { std::alloc::alloc(layout) };
    if base.is_null() {
        return base;
    }
    unsafe { base.cast::<usize>().write_unaligned(size) };
    unsafe { base.add(16) }
}

#[cfg(all(feature = "wasm", target_arch = "wasm32", target_os = "unknown"))]
#[no_mangle]
unsafe extern "C" fn samplerlib_wasm_free(pointer: *mut u8) {
    if pointer.is_null() {
        return;
    }
    let base = unsafe { pointer.sub(16) };
    let size = unsafe { base.cast::<usize>().read_unaligned() };
    if let Some(allocation_size) = size.checked_add(16) {
        if let Ok(layout) = std::alloc::Layout::from_size_align(allocation_size, 16) {
            unsafe { std::alloc::dealloc(base, layout) };
        }
    }
}
