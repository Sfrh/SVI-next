//! The console SDK's texture library, `xg_xs.dll` (its PC build for tools,
//! `xbox\bin\devpctools\gen9` of the GDK), as the [`External`] address
//! computer of `svi_formats::texture`: the layouts that crate has no
//! address equation for (depth's `64KB_Z_X`, render targets' `64KB_R_X`
//! with mips or slices, the other XOR modes, multisampled ones) are copied
//! by XG's own `CopyFromSubresource` / `CopyIntoSubresource`, for the
//! console the title runs as (`XGSetHardwareVersion`: Lockhart for Series
//! S, Anaconda for Series X).
//!
//! Loaded from the folder `[paths].xg_dir` in `svi.toml` (or
//! `SVI_XG_DIR`) names; without it nothing changes. XG describes a
//! texture by format, size and swizzle mode; the format here stands in by
//! its element size (an unsigned integer format, or BC1/BC3 for 8- and
//! 16-byte blocks), which is what the layout depends on. A computer whose
//! size differs from the crate's own layout is not used (said once): the
//! two must agree on where every mip lies.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use svi_formats::texture::{Desc, Dimension, External, Layout};

#[repr(C)]
struct Texture2dDesc {
    width: u32,
    height: u32,
    mips: u32,
    array: u32,
    format: u32,
    samples: u32,
    quality: u32,
    usage: u32,
    bind: u32,
    cpu: u32,
    misc: u32,
    swizzle: u32,
    pitch: u32,
}

#[repr(C)]
struct Texture3dDesc {
    width: u32,
    height: u32,
    depth: u32,
    mips: u32,
    format: u32,
    usage: u32,
    bind: u32,
    cpu: u32,
    misc: u32,
    swizzle: u32,
    pitch: u32,
}

type SetHardware = unsafe extern "C" fn(u32);
type CreateBvh = unsafe extern "C" fn(*mut *mut Computer) -> i32;
/// `XGBVHComputer::DecompressBVH(const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC&)`.
type DecompressFn = unsafe extern "C" fn(*mut Computer, *const c_void) -> i32;
/// Its vtable slot. MSVC puts overloads in reverse order of declaration:
/// slot 4 is the legacy form (it compares its fourth argument with the
/// compressed header's size), slot 5 this one (it reads the description's
/// `Inputs.Type` at byte 8, `Dest` at 0 and `Source` at 32), read off the
/// GDK 2026.10 PC build's code.
const DECOMPRESS: usize = 5;
type Create2d = unsafe extern "C" fn(*const Texture2dDesc, *mut *mut Computer) -> i32;
type Create3d = unsafe extern "C" fn(*const Texture3dDesc, *mut *mut Computer) -> i32;

/// `XGTextureAddressComputer`: a C++ object, its vtable first.
#[repr(C)]
struct Computer {
    vtable: *const [usize; 10],
}

// Vtable slots (xg_xs.h, in declaration order).
const SIZE_BYTES: usize = 3;
const COPY_INTO: usize = 8;
const COPY_FROM: usize = 9;

type SizeFn = unsafe extern "C" fn(*mut Computer) -> u64;
type CopyIntoFn = unsafe extern "C" fn(*mut Computer, *mut c_void, u32, u32, *const c_void, u32, u32) -> i32;
type CopyFromFn = unsafe extern "C" fn(*mut Computer, *mut c_void, u32, u32, u32, *const c_void, u32, u32) -> i32;

struct Xg {
    create2d: Create2d,
    create3d: Create3d,
    create_bvh: CreateBvh,
    /// The BVH computer, made on first use, used by one call at a time.
    bvh: Mutex<usize>,
    /// Computers by description; `0`: XG refused it, or its layout
    /// disagrees with ours. ponytail: never released (a few hundred kinds).
    computers: Mutex<HashMap<DescKey, usize>>,
}

type DescKey = (u8, u32, u32, u32, u32, u32, u32, u32, u32);

fn key(d: &Desc) -> DescKey {
    let dim = match d.dimension {
        Dimension::Tex1d => 1,
        Dimension::Tex2d => 2,
        Dimension::Tex3d => 3,
    };
    (dim, d.width, d.height, d.depth, d.mips, d.element_bytes, d.block, d.samples, d.swizzle.0)
}

/// A format of the same element size: what XG's layout depends on.
fn stand_in(d: &Desc) -> Option<u32> {
    Some(match (d.block, d.element_bytes) {
        (4, 8) => 71,  // BC1_UNORM
        (4, 16) => 77, // BC3_UNORM
        (1, 1) => 62,  // R8_UINT
        (1, 2) => 57,  // R16_UINT
        (1, 4) => 42,  // R32_UINT
        (1, 8) => 17,  // R32G32_UINT
        (1, 16) => 3,  // R32G32B32A32_UINT
        _ => return None,
    })
}

// SAFETY: the function pointers are XG's exports; computers are only read
// by the copies (XG's layouts are immutable once made).
unsafe impl Send for Xg {}
unsafe impl Sync for Xg {}

static XG: OnceLock<Xg> = OnceLock::new();

impl Xg {
    /// The computer for `layout`, made once.
    fn computer(&self, layout: &Layout) -> Option<*mut Computer> {
        let d = &layout.desc;
        let mut all = self.computers.lock().unwrap_or_else(|e| e.into_inner());
        let at = *all.entry(key(d)).or_insert_with(|| {
            let made = self.make(d);
            // SAFETY: a live computer XG made.
            let size = made.map(|c| unsafe { vfn::<SizeFn>(c, SIZE_BYTES)(c) });
            match (made, size) {
                (Some(c), Some(size)) if size == layout.size => c as usize,
                (made, size) => {
                    tracing::warn!(desc = ?d, xg = ?size, ours = layout.size, made = made.is_some(),
                        "xg: a texture layout XG does not make, or of another size than ours: not copied by XG");
                    0
                }
            }
        });
        (at != 0).then_some(at as *mut Computer)
    }

    fn make(&self, d: &Desc) -> Option<*mut Computer> {
        let format = stand_in(d)?;
        // Sampled only: a render target's bind adds compression metadata
        // planes to XG's size, which the title's memory does not hold here.
        let bind = 0x8;
        let mut out = std::ptr::null_mut();
        // SAFETY: XG's documented entry points with descriptions it reads.
        let hr = unsafe {
            match d.dimension {
                Dimension::Tex3d => (self.create3d)(
                    &Texture3dDesc {
                        width: d.width,
                        height: d.height,
                        depth: d.depth,
                        mips: d.mips,
                        format,
                        usage: 0,
                        bind,
                        cpu: 0,
                        misc: 0,
                        swizzle: d.swizzle.0,
                        pitch: 0,
                    },
                    &mut out,
                ),
                _ => (self.create2d)(
                    &Texture2dDesc {
                        width: d.width,
                        height: d.height.max(1),
                        mips: d.mips,
                        array: d.depth.max(1),
                        format,
                        samples: d.samples.max(1),
                        quality: 0,
                        usage: 0,
                        bind,
                        cpu: 0,
                        misc: 0,
                        swizzle: d.swizzle.0,
                        pitch: 0,
                    },
                    &mut out,
                ),
            }
        };
        (hr >= 0 && !out.is_null()).then_some(out)
    }
}

/// Slot `i` of `c`'s vtable as `T`.
///
/// # Safety
/// `c` is a live computer and `T` slot `i`'s signature.
unsafe fn vfn<T: Copy>(c: *mut Computer, i: usize) -> T {
    // SAFETY: per the caller.
    unsafe { std::mem::transmute_copy(&(*(*c).vtable)[i]) }
}

/// D3D's subresource number of `mip` of `slice`.
fn subresource(d: &Desc, mip: u32, slice: u32) -> u32 {
    if d.dimension == Dimension::Tex3d { mip } else { mip + slice * d.mips }
}

struct XgExternal;

impl External for XgExternal {
    fn detile(&self, layout: &Layout, tiled: &[u8], mip: u32, slice: u32, linear: &mut [u8], row_pitch: usize, depth_pitch: usize) -> bool {
        let Some(xg) = XG.get() else { return false };
        let Some(c) = xg.computer(layout) else { return false };
        // SAFETY: XG reads the subresource out of `tiled` (checked by the
        // caller to hold the layout up to this mip) and writes its rows into
        // `linear`, which the caller sized by the same pitches.
        unsafe {
            vfn::<CopyFromFn>(c, COPY_FROM)(
                c,
                linear.as_mut_ptr().cast(),
                0,
                subresource(&layout.desc, mip, slice),
                0,
                tiled.as_ptr().cast(),
                row_pitch as u32,
                depth_pitch as u32,
            ) >= 0
        }
    }

    fn tile(&self, layout: &Layout, tiled: &mut [u8], mip: u32, slice: u32, linear: &[u8], row_pitch: usize, depth_pitch: usize) -> bool {
        let Some(xg) = XG.get() else { return false };
        let Some(c) = xg.computer(layout) else { return false };
        // SAFETY: as in `detile`, the other way (`tiled` holds the whole layout).
        unsafe {
            vfn::<CopyIntoFn>(c, COPY_INTO)(
                c,
                tiled.as_mut_ptr().cast(),
                0,
                subresource(&layout.desc, mip, slice),
                linear.as_ptr().cast(),
                row_pitch as u32,
                depth_pitch as u32,
            ) >= 0
        }
    }
}

static EXTERNAL: XgExternal = XgExternal;

/// Rehydrates (decompresses) one ray-tracing structure on the CPU with XG:
/// `desc` is a `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` whose
/// `Source` is the packed structure and `Dest` where it unpacks to, both
/// mapped here, its geometries' buffers readable. `None` without XG; else
/// XG's HRESULT.
///
/// # Safety
/// As said: every address the description names is mapped as it says.
pub unsafe fn decompress_bvh(desc: *const c_void) -> Option<i32> {
    let xg = XG.get()?;
    let mut bvh = xg.bvh.lock().unwrap_or_else(|e| e.into_inner());
    if *bvh == 0 {
        let mut c = std::ptr::null_mut();
        // SAFETY: XG's documented factory.
        if unsafe { (xg.create_bvh)(&mut c) } < 0 || c.is_null() {
            return None;
        }
        *bvh = c as usize;
    }
    let c = *bvh as *mut Computer;
    // SAFETY: per the caller; the computer is live and used by us alone here.
    Some(unsafe { vfn::<DecompressFn>(c, DECOMPRESS)(c, desc) })
}

/// Whether XG is loaded (`load`).
pub fn loaded() -> bool {
    XG.get().is_some()
}

/// Loads XG from `dir` (the GDK's `xbox\bin\devpctools\gen9`, or any folder
/// holding its PC `xg_xs.dll`) for `series_s` hardware and makes it the
/// texture crate's [`External`] computer.
pub fn load(dir: &std::path::Path, series_s: bool) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let path = dir.join("xg_xs.dll");
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated full path; the DLL's own folder and System32
    // are searched for what it imports.
    let module = unsafe {
        LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    if module.is_null() {
        return Err(format!("{} could not be loaded: {}", path.display(), std::io::Error::last_os_error()));
    }
    let proc = |name: &[u8]| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr()) }.ok_or_else(|| format!("xg_xs.dll has no {}", String::from_utf8_lossy(&name[..name.len() - 1])))
    };
    // SAFETY: the exports' documented signatures (xg_xs.h).
    let (set, create2d, create3d, create_bvh) = unsafe {
        (
            std::mem::transmute::<_, SetHardware>(proc(b"XGSetHardwareVersion\0")?),
            std::mem::transmute::<_, Create2d>(proc(b"XGCreateTexture2DComputer\0")?),
            std::mem::transmute::<_, Create3d>(proc(b"XGCreateTexture3DComputer\0")?),
            std::mem::transmute::<_, CreateBvh>(proc(b"XGCreateBVHComputer\0")?),
        )
    };
    // XG_HARDWARE_VERSION_XBOX_SCARLETT_LOCKHART = 4, _ANACONDA = 5.
    // SAFETY: before any computer is made.
    unsafe { set(if series_s { 4 } else { 5 }) };
    XG.set(Xg { create2d, create3d, create_bvh, bvh: Mutex::new(0), computers: Mutex::default() }).map_err(|_| "xg loaded twice".to_owned())?;
    svi_formats::texture::set_external(&EXTERNAL);
    tracing::info!(path = %path.display(), console = if series_s { "Series S" } else { "Series X" },
        "xg: the console SDK's texture library copies the layouts we have no address equation for");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_match_xg_xs_h() {
        assert_eq!(size_of::<Texture2dDesc>(), 52);
        assert_eq!(size_of::<Texture3dDesc>(), 44);
    }

    /// With the GDK at `SVI_XG_DIR`: XG detiles a depth-style 64KB_Z_X
    /// texture with mips, and tiling it back gives the same bytes.
    #[test]
    fn xg_round_trips_a_z_x_texture() {
        let Some(dir) = std::env::var_os("SVI_XG_DIR") else {
            eprintln!("SVI_XG_DIR not set; skipped");
            return;
        };
        if XG.get().is_none() {
            load(std::path::Path::new(&dir), false).unwrap();
        }
        let d = Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 256,
            depth: 1,
            mips: 4,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: svi_formats::texture::Swizzle::SW_64KB_Z_X,
        };
        let layout = Layout::new(&d).unwrap();
        assert!(!layout.addressable() && layout.copyable());
        let tiled: Vec<u8> = (0..layout.size as usize).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let pitch = 512 * 4;
        let len = pitch * 256;
        let mut linear = vec![0u8; len];
        layout.detile(&tiled, 0, 0, &mut linear, pitch, len).unwrap();
        let mut back = tiled.clone();
        back[..].fill(0);
        layout.tile(&mut back, 0, 0, &linear, pitch, len).unwrap();
        let mut again = vec![0u8; len];
        layout.detile(&back, 0, 0, &mut again, pitch, len).unwrap();
        assert_eq!(linear, again);
        assert!(linear.iter().any(|&b| b != 0));
    }
    /// With the GDK at `SVI_XG_DIR`: where our own address equations
    /// exist, they give what XG gives, mip by mip and slice by slice.
    #[test]
    fn our_detile_agrees_with_xg() {
        use svi_formats::texture::Swizzle;
        let Some(dir) = std::env::var_os("SVI_XG_DIR") else {
            eprintln!("SVI_XG_DIR not set; skipped");
            return;
        };
        if XG.get().is_none() {
            load(std::path::Path::new(&dir), false).unwrap();
        }
        let mut bad = Vec::new();
        let mut checked = 0;
        for swizzle in [Swizzle::SW_256B_S, Swizzle::SW_4KB_S, Swizzle::SW_4KB_D, Swizzle::SW_64KB_S, Swizzle::SW_64KB_D, Swizzle::SW_64KB_S_T, Swizzle::SW_64KB_R_X] {
            for (w, h, depth, mips, bytes, block, dim) in [
                (256, 256, 1, 1, 4, 1, Dimension::Tex2d),
                (300, 170, 1, 6, 4, 1, Dimension::Tex2d),
                (512, 512, 3, 10, 8, 1, Dimension::Tex2d),
                (1024, 512, 1, 11, 16, 4, Dimension::Tex2d),
                (128, 128, 2, 8, 8, 4, Dimension::Tex2d),
                (64, 64, 1, 7, 2, 1, Dimension::Tex2d),
                (64, 32, 16, 4, 4, 1, Dimension::Tex3d),
            ] {
                let d = Desc { dimension: dim, width: w, height: h, depth, mips, element_bytes: bytes, block, samples: 1, swizzle };
                let Ok(layout) = Layout::new(&d) else { continue };
                if !layout.addressable() {
                    continue;
                }
                let Some(c) = XG.get().unwrap().computer(&layout) else {
                    // SAFETY: a computer XG made, only asked its size.
                    let xg = XG.get().unwrap().make(&d).map(|c| unsafe { vfn::<SizeFn>(c, SIZE_BYTES)(c) });
                    bad.push(format!("{d:?}: XG size {xg:?}, ours {}", layout.size));
                    continue;
                };
                let _ = c;
                let tiled: Vec<u8> = (0..layout.size as usize).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
                let slices = if dim == Dimension::Tex3d { 1 } else { depth };
                for slice in 0..slices {
                    for mip in 0..mips {
                        let mw = ((w >> mip).max(1)).div_ceil(block) as usize;
                        let mh = ((h >> mip).max(1)).div_ceil(block) as usize;
                        let md = if dim == Dimension::Tex3d { (depth >> mip).max(1) as usize } else { 1 };
                        let pitch = mw * bytes as usize;
                        let len = pitch * mh * md;
                        let mut ours = vec![0u8; len];
                        let mut theirs = vec![0u8; len];
                        layout.detile(&tiled, mip, slice, &mut ours, pitch, pitch * mh).unwrap();
                        assert!(EXTERNAL.detile(&layout, &tiled, mip, slice, &mut theirs, pitch, pitch * mh));
                        checked += 1;
                        if ours != theirs {
                            let first = ours.iter().zip(&theirs).position(|(a, b)| a != b).unwrap();
                            bad.push(format!("{swizzle:?} {w}x{h}x{depth} {bytes}B block {block} {dim:?}: mip {mip} slice {slice} differs from byte {first}"));
                        }
                    }
                }
            }
        }
        eprintln!("compared {checked} subresources");
        assert!(bad.is_empty(), "{} differ:
{}", bad.len(), bad.join("
"));
    }
    /// With `SVI_XG_DIR`: `DecompressBVH` (slot 5) refuses a top-level
    /// description at once (it unpacks bottom levels only), touching no
    /// address: the slot is the description form.
    #[test]
    fn decompress_refuses_a_top_level() {
        let Some(dir) = std::env::var_os("SVI_XG_DIR") else { return };
        if XG.get().is_none() {
            load(std::path::Path::new(&dir), false).unwrap();
        }
        // Dest, Inputs (Type 0 = top level, ...), Source, Scratch: 48 bytes.
        let desc = [0u64; 6];
        // SAFETY: XG returns before reading any address the description names.
        let hr = unsafe { decompress_bvh(desc.as_ptr().cast()) };
        assert_eq!(hr, Some(0x8007_0057_u32 as i32));
    }
}
