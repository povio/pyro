//! IOSurfaces that carry a frame's pixels to the shell: Core Animation shows a surface as a
//! layer's contents without another copy, and Swift receives it as a pointer (same process).

use std::ffi::c_void;

type CFTypeRef = *const c_void;

#[repr(C)]
struct Opaque {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: Opaque;
    static kCFTypeDictionaryValueCallBacks: Opaque;
    fn CFDictionaryCreateMutable(alloc: CFTypeRef, capacity: isize, keys: *const Opaque, values: *const Opaque) -> CFTypeRef;
    fn CFDictionarySetValue(dict: CFTypeRef, key: CFTypeRef, value: CFTypeRef);
    fn CFNumberCreate(alloc: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    static kIOSurfaceWidth: CFTypeRef;
    static kIOSurfaceHeight: CFTypeRef;
    static kIOSurfaceBytesPerElement: CFTypeRef;
    static kIOSurfacePixelFormat: CFTypeRef;
    fn IOSurfaceCreate(properties: CFTypeRef) -> CFTypeRef;
    fn IOSurfaceLock(surface: CFTypeRef, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: CFTypeRef, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: CFTypeRef) -> *mut u8;
    fn IOSurfaceGetBytesPerRow(surface: CFTypeRef) -> usize;
}

const CF_NUMBER_SINT32: isize = 3;
/// 'RGBA': the renderer's own byte order, so a frame is copied row by row with no swap.
const RGBA: i32 = 0x5247_4241;

/// One RGBA surface. Released when dropped; a layer showing it keeps its own reference.
pub struct Surface {
    raw: CFTypeRef,
    pub width: u32,
    pub height: u32,
}

// SAFETY: an IOSurface may be used from any thread; writes are bracketed by its lock.
unsafe impl Send for Surface {}

impl Surface {
    pub fn new(width: u32, height: u32) -> Option<Surface> {
        // SAFETY: plain Core Foundation calls with valid arguments; every object created here is
        // released here, except the surface, which `Drop` releases.
        unsafe {
            let dict = CFDictionaryCreateMutable(
                std::ptr::null(),
                0,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            for (key, value) in [
                (kIOSurfaceWidth, width as i32),
                (kIOSurfaceHeight, height as i32),
                (kIOSurfaceBytesPerElement, 4),
                (kIOSurfacePixelFormat, RGBA),
            ] {
                let n = CFNumberCreate(std::ptr::null(), CF_NUMBER_SINT32, (&raw const value).cast());
                CFDictionarySetValue(dict, key, n);
                CFRelease(n);
            }
            let raw = IOSurfaceCreate(dict);
            CFRelease(dict);
            (!raw.is_null()).then_some(Surface { raw, width, height })
        }
    }

    /// The `IOSurfaceRef`, for the shell.
    pub fn pointer(&self) -> u64 {
        self.raw as u64
    }

    /// Writes straight RGBA8 (`width * 4` bytes per row).
    pub fn write_rgba(&self, rgba: &[u8]) {
        let (w, h) = (self.width as usize, self.height as usize);
        if rgba.len() < w * h * 4 {
            return;
        }
        // SAFETY: the surface is locked for the write; rows are `stride >= w * 4` bytes and
        // there are `h` of them (the surface was created `w` x `h`, 4 bytes per element).
        unsafe {
            if IOSurfaceLock(self.raw, 0, std::ptr::null_mut()) != 0 {
                return;
            }
            let base = IOSurfaceGetBaseAddress(self.raw);
            let stride = IOSurfaceGetBytesPerRow(self.raw);
            for y in 0..h {
                let src = &rgba[y * w * 4..(y + 1) * w * 4];
                let dst = std::slice::from_raw_parts_mut(base.add(y * stride), w * 4);
                dst.copy_from_slice(src);
            }
            IOSurfaceUnlock(self.raw, 0, std::ptr::null_mut());
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: `raw` is the reference `IOSurfaceCreate` returned.
        unsafe { CFRelease(self.raw) }
    }
}
