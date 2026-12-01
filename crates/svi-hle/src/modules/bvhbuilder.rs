//! The title's ray-tracing structure builder, `XboxBvhBuilder.dll`: a C++
//! class whose methods take the public DXR descriptions
//! (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` and friends, as in
//! `d3d12.h`) and record the builder's compute programs into the list.
//!
//! Step 1 of replacing it: the methods the title imports are passed through
//! to the title's DLL, and what they are asked is counted and logged (a line
//! every 5 s, and the first builds in full). Nothing is changed. Step 2 (our
//! own builder writing the console's node format) needs these figures: which
//! kinds of structure, how many triangles, which flags, updates, compaction.
//!
//! `this` is the first argument of each method (the x64 convention), so the
//! wrappers are plain `extern "system"` functions.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The DLL's name as the title imports it.
pub const DLL: &str = "xboxbvhbuilder.dll";

const BATCHED2: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const COPY: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z";
const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";
const REHYDRATE2: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z";

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Inputs {
    /// 0 top level, 1 bottom level.
    kind: u32,
    flags: u32,
    count: u32,
    /// 0 an array, 1 an array of pointers.
    layout: u32,
    /// Top level: the instances' GPU address; bottom: the geometries.
    descs: u64,
}

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    dest: u64,
    inputs: Inputs,
    source: u64,
    scratch: u64,
}

/// `D3D12XBOX_XDXR_STREAM_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Stream {
    size: usize,
    data: *const c_void,
}

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC`.
#[repr(C)]
struct Postbuild {
    dest: u64,
    kind: u32,
}

/// `D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2`.
#[repr(C)]
struct Batched2 {
    desc: Desc,
    postbuilds: u32,
    postbuild: *const Postbuild,
    extra: Stream,
}

/// `D3D12_RAYTRACING_GEOMETRY_DESC`: kind 0 triangles, 1 boxes. Triangles:
/// transform, index and vertex format, index and vertex count, index
/// buffer, vertex start and stride. Boxes: count, start, stride.
#[repr(C)]
struct Geometry {
    kind: u32,
    flags: u32,
    w: [u64; 6],
}

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO`.
#[repr(C)]
struct Prebuild {
    result: u64,
    scratch: u64,
    update: u64,
}

type Batched2Fn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const Batched2);
type CopyFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64, u32);
type PrebuildFn = unsafe extern "system" fn(*mut c_void, *const Inputs, *const Stream, *mut Prebuild);
type Rehydrate2Fn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const Desc, *const u64) -> i32;

/// The title DLL's own methods, by the order of [`NAMES`].
static ORIGINAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
const NAMES: [&str; 4] = [BATCHED2, COPY, PREBUILD, REHYDRATE2];

/// Our wrapper for the title DLL's export `name` at `address`, if we wrap it.
pub fn wrap(name: &str, address: usize) -> Option<usize> {
    let i = NAMES.iter().position(|n| *n == name)?;
    ORIGINAL[i].store(address, Relaxed);
    static SAID: OnceLock<()> = OnceLock::new();
    SAID.get_or_init(|| tracing::info!("bvh builder: the title's builder is observed (counted, then passed through)"));
    Some(match i {
        0 => batched2 as Batched2Fn as usize,
        1 => copy as CopyFn as usize,
        2 => prebuild as PrebuildFn as usize,
        _ => rehydrate2 as Rehydrate2Fn as usize,
    })
}

/// [`wrap`] for `SVI_BVH_LOG` alone: the methods that only count and
/// log (builds, copies, size asks); the packed structures' unpacking stays
/// the title's.
pub fn observe(name: &str, address: usize) -> Option<usize> {
    if !ask_log() || name == REHYDRATE2 {
        return None;
    }
    wrap(name, address)
}

fn original<T: Copy>(i: usize) -> T {
    let at = ORIGINAL[i].load(Relaxed);
    // SAFETY: `wrap` stored the title DLL's export of this signature before
    // its import could be called.
    unsafe { std::mem::transmute_copy(&at) }
}

/// Counts since the last line.
#[derive(Default)]
struct Stats {
    calls: u64,
    tops: u64,
    bottoms: u64,
    updates: u64,
    instances: u64,
    triangle_geometries: u64,
    box_geometries: u64,
    triangles: u64,
    boxes: u64,
    most_triangles: u64,
    transforms: u64,
    /// Flags seen (bits: allow update 1, compaction 2, fast trace 4, fast
    /// build 8, minimize memory 0x10, perform update 0x20).
    flags: u32,
    /// (index format, vertex format, stride) seen, first 8.
    formats: Vec<(u32, u32, u64)>,
    postbuild: [u64; 4],
    extra: u64,
    copies: [u64; 5],
    prebuilds: u64,
    prebuild_bytes: u64,
    rehydrates: u64,
    rehydrated: u64,
    /// Of those, unpacked on the CPU by XG, and their bytes.
    on_cpu: u64,
    on_cpu_bytes: u64,
    /// Left to the title's own programs (no XG, memory not mapped, refused).
    passed_on: u64,
    cpu_detailed: u32,
    detailed: u32,
}

static STATS: Mutex<Option<(Instant, Stats)>> = Mutex::new(None);

fn with_stats(f: impl FnOnce(&mut Stats)) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let (since, stats) = s.get_or_insert_with(|| (Instant::now(), Stats::default()));
    f(stats);
    if since.elapsed() >= Duration::from_secs(5) {
        let secs = since.elapsed().as_secs_f64();
        log(stats, secs);
        let detailed = stats.detailed;
        let cpu_detailed = stats.cpu_detailed;
        *stats = Stats { detailed, cpu_detailed, ..Stats::default() };
        *since = Instant::now();
    }
}

fn log(s: &Stats, secs: f64) {
    tracing::info!(
        "bvh builder per second: {:.1} builds ({:.1} top levels of {:.0} instances, {:.1} bottom levels, {:.1} updates); \
         bottom levels: {:.1} triangle and {:.1} box geometries, {:.0} triangles and {:.0} boxes, at most {} triangles in one, \
         {} with a transform; flags seen {:#x}; formats (index, vertex, stride) {:?}; postbuild infos (compacted, tools, \
         serialization, current) {:?}; {} with extra options; copies (clone, compact, tools, serialize, deserialize) {:?}; \
         {:.1} prebuild asks ({:.1} MB asked); {:.1} rehydrations of {:.1} structures ({} unpacked on the CPU by XG, {:.1} MB; {} left to the title's programs)",
        s.calls as f64 / secs,
        s.tops as f64 / secs,
        s.instances as f64 / secs,
        s.bottoms as f64 / secs,
        s.updates as f64 / secs,
        s.triangle_geometries as f64 / secs,
        s.box_geometries as f64 / secs,
        s.triangles as f64 / secs,
        s.boxes as f64 / secs,
        s.most_triangles,
        s.transforms,
        s.flags,
        s.formats,
        s.postbuild,
        s.extra,
        s.copies,
        s.prebuilds as f64 / secs,
        s.prebuild_bytes as f64 / 1e6 / secs,
        s.rehydrates as f64 / secs,
        s.rehydrated as f64 / secs,
        s.on_cpu,
        s.on_cpu_bytes as f64 / 1e6,
        s.passed_on,
    );
}

/// The geometries of bottom-level `inputs`.
///
/// # Safety
/// `inputs` describes `count` geometries readable on the CPU, as the API asks.
unsafe fn geometries(inputs: &Inputs) -> Vec<&'static Geometry> {
    let n = inputs.count as usize;
    if inputs.descs == 0 || n == 0 {
        return Vec::new();
    }
    // SAFETY: per the caller.
    unsafe {
        if inputs.layout == 0 {
            std::slice::from_raw_parts(inputs.descs as *const Geometry, n).iter().collect()
        } else {
            std::slice::from_raw_parts(inputs.descs as *const *const Geometry, n)
                .iter()
                .filter_map(|g| g.as_ref())
                .collect()
        }
    }
}

/// `SVI_BVH_LOG=1`: every build and copy the title asks for, one line
/// each ("bvh ask:"), the first 40,000: to find what the structures that
/// come out wrong have in common (their address is their destination).
fn ask_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SVI_BVH_LOG").is_some_and(|v| v == "1"))
}

/// With [`ask_log`]: by structure, the slot its compacted size was last
/// asked into, to read what the title finds there when it copies it.
static SIZE_SLOTS: Mutex<Option<std::collections::HashMap<u64, u64>>> = Mutex::new(None);

fn ask(text: impl FnOnce() -> String) {
    static SAID: AtomicUsize = AtomicUsize::new(0);
    if ask_log() && SAID.fetch_add(1, Relaxed) < 40_000 {
        tracing::info!("bvh ask: {}", text());
    }
}

/// Counts one build.
///
/// # Safety
/// As [`geometries`].
unsafe fn count(s: &mut Stats, d: &Desc, postbuild: &[Postbuild], extra: &Stream) {
    s.calls += 1;
    s.flags |= d.inputs.flags;
    if d.inputs.flags & 0x20 != 0 {
        s.updates += 1;
    }
    for p in postbuild {
        if let Some(c) = s.postbuild.get_mut(p.kind as usize) {
            *c += 1;
        }
        if p.kind == 0 && ask_log() {
            SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(d.dest, p.dest);
            ask(|| format!("size slot {:#x} of {:#x}", p.dest, d.dest));
            #[cfg(all(windows, feature = "diagnostics"))]
            svi_gpu::bvh_compact_source(d.dest);
        }
    }
    if extra.size != 0 {
        s.extra += 1;
    }
    if d.inputs.kind == 0 {
        s.tops += 1;
        s.instances += u64::from(d.inputs.count);
        ask(|| format!("top {:#x} from {:#x} flags {:#x} instances {}", d.dest, d.source, d.inputs.flags, d.inputs.count));
        return;
    }
    s.bottoms += 1;
    let mut triangles = 0;
    // SAFETY: per the caller.
    for g in unsafe { geometries(&d.inputs) } {
        if g.kind == 0 {
            s.triangle_geometries += 1;
            let (index_format, vertex_format) = (g.w[1] as u32, (g.w[1] >> 32) as u32);
            let (index_count, vertex_count) = (g.w[2] as u32, (g.w[2] >> 32) as u32);
            let n = u64::from(if index_format == 0 { vertex_count } else { index_count } / 3);
            triangles += n;
            if g.w[0] != 0 {
                s.transforms += 1;
            }
            let f = (index_format, vertex_format, g.w[5]);
            if s.formats.len() < 8 && !s.formats.contains(&f) {
                s.formats.push(f);
            }
        } else {
            s.box_geometries += 1;
            s.boxes += g.w[0];
        }
    }
    s.triangles += triangles;
    s.most_triangles = s.most_triangles.max(triangles);
    ask(|| {
        // SAFETY: per the caller.
        let shapes: Vec<String> = unsafe { geometries(&d.inputs) }
            .iter()
            .map(|g| format!("k{} f{:#x} w{:x?}", g.kind, g.flags, g.w))
            .collect();
        format!(
            "build {:#x} from {:#x} flags {:#x} triangles {triangles} postbuilds {} extra {} geometries [{}]",
            d.dest,
            d.source,
            d.inputs.flags,
            postbuild.len(),
            extra.size,
            shapes.join("; ")
        )
    });
    if s.detailed < 16 {
        s.detailed += 1;
        tracing::info!(
            dest = format_args!("{:#x}", d.dest),
            source = format_args!("{:#x}", d.source),
            scratch = format_args!("{:#x}", d.scratch),
            flags = format_args!("{:#x}", d.inputs.flags),
            geometries = d.inputs.count,
            layout = d.inputs.layout,
            triangles,
            extra = extra.size,
            "bvh builder: a bottom-level build"
        );
    }
}

unsafe extern "system" fn batched2(this: *mut c_void, list: *mut c_void, n: u32, descs: *const Batched2) {
    if !descs.is_null() {
        // SAFETY: the title passes `n` descriptions, their postbuild arrays
        // and geometries readable on the CPU (the API's rules).
        let all = unsafe { std::slice::from_raw_parts(descs, n as usize) };
        with_stats(|s| {
            for b in all {
                let post = if b.postbuild.is_null() {
                    &[][..]
                } else {
                    // SAFETY: as above.
                    unsafe { std::slice::from_raw_parts(b.postbuild, b.postbuilds as usize) }
                };
                // SAFETY: as above.
                unsafe { count(s, &b.desc, post, &b.extra) };
            }
        });
    }
    // SAFETY: the title's own method with the title's own arguments.
    unsafe { original::<Batched2Fn>(0)(this, list, n, descs) }
}

unsafe extern "system" fn copy(this: *mut c_void, list: *mut c_void, dest: u64, source: u64, mode: u32) {
    ask(|| format!("copy {dest:#x} from {source:#x} mode {mode}"));
    // What the title read to place it (run CU-on: the size the card stored,
    // `(dw1 + 1) * 64` of the source when it ran, or an older value).
    if mode == 1 && ask_log() {
        let slot = SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&source).copied());
        if let Some(slot) = slot
            && mapped(slot, 8, false)
        {
            // SAFETY: mapped, checked above.
            let value = unsafe { (slot as *const u64).read_unaligned() };
            ask(|| format!("compact {dest:#x} from {source:#x}: slot {slot:#x} holds {value:#x}"));
        } else {
            ask(|| format!("compact {dest:#x} from {source:#x}: no slot known"));
        }
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if mode == 1 {
        svi_gpu::bvh_compact_copy(dest, source);
    }
    with_stats(|s| {
        if let Some(c) = s.copies.get_mut(mode as usize) {
            *c += 1;
        }
    });
    // SAFETY: as in `batched2`.
    unsafe { original::<CopyFn>(1)(this, list, dest, source, mode) }
}

unsafe extern "system" fn prebuild(this: *mut c_void, inputs: *const Inputs, extra: *const Stream, out: *mut Prebuild) {
    // SAFETY: as in `batched2`.
    unsafe { original::<PrebuildFn>(2)(this, inputs, extra, out) };
    // SAFETY: the method has filled `out`.
    let asked = unsafe { out.as_ref() }.map_or(0, |p| p.result);
    with_stats(|s| {
        s.prebuilds += 1;
        s.prebuild_bytes += asked;
    });
}

unsafe extern "system" fn rehydrate2(this: *mut c_void, list: *mut c_void, n: u32, descs: *const Desc, sizes: *const u64) -> i32 {
    if descs.is_null() || n == 0 {
        // SAFETY: as in `batched2`.
        return unsafe { original::<Rehydrate2Fn>(3)(this, list, n, descs, sizes) };
    }
    // SAFETY: the title passes `n` descriptions (and `n` sizes, or none).
    let all = unsafe { std::slice::from_raw_parts(descs, n as usize) };
    let sizes_all = (!sizes.is_null()).then(|| unsafe { std::slice::from_raw_parts(sizes, n as usize) });
    for (i, d) in all.iter().enumerate() {
        ask(|| format!("rehydrate {:#x} flags {:#x} size {:?}", d.dest, d.inputs.flags, sizes_all.map(|s| s[i])));
    }
    // The packed structures come from the title's data (streamed in by the
    // CPU), so they are in title memory when the title records this; XG
    // unpacks them here, on the CPU, into their destinations, which the
    // programs that walk them read later in this list or after. The title's
    // own unpacking programs need the structure builder on the card.
    let mut left = Vec::new();
    let (mut done, mut bytes) = (0u64, 0u64);
    for (i, d) in all.iter().enumerate() {
        // SAFETY: as above.
        match unsafe { rehydrate_on_cpu(d) } {
            Some(len) => {
                done += 1;
                bytes += len as u64;
            }
            None => left.push(i),
        }
    }
    let first = all.first().map(|d| (d.dest, d.source));
    with_stats(|s| {
        s.rehydrates += 1;
        s.rehydrated += u64::from(n);
        s.on_cpu += done;
        s.on_cpu_bytes += bytes;
        s.passed_on += left.len() as u64;
        if s.cpu_detailed < 8 {
            s.cpu_detailed += 1;
            tracing::info!(
                n,
                on_cpu = done,
                passed_on = left.len(),
                first = ?first.map(|(d, s)| format!("{d:#x} <- {s:#x}")),
                size0 = ?sizes_all.and_then(|z| z.first().copied()),
                "bvh builder: a batch of packed structures"
            );
        }
    });
    if left.is_empty() {
        return 0;
    }
    let rest: Vec<Desc> = left.iter().map(|&i| all[i]).collect();
    let rest_sizes: Option<Vec<u64>> = sizes_all.map(|z| left.iter().map(|&i| z[i]).collect());
    // SAFETY: as in `batched2`, with the subset of the title's own arrays.
    unsafe {
        original::<Rehydrate2Fn>(3)(
            this,
            list,
            rest.len() as u32,
            rest.as_ptr(),
            rest_sizes.as_ref().map_or(std::ptr::null(), |z| z.as_ptr()),
        )
    }
}

/// Whether `[at, at + len)` is committed, readable (and, with `write`,
/// writable) memory of this process.
fn mapped(at: u64, len: u64, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    const WRITABLE: u32 = 0x04 | 0x08 | 0x40 | 0x80;
    if at == 0 || len == 0 {
        return false;
    }
    let (mut p, end) = (at as usize, (at + len) as usize);
    while p < end {
        // SAFETY: a query into a structure of the right size.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(p as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return false;
        }
        let protect = info.Protect;
        if info.State != MEM_COMMIT || protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 || write && protect & WRITABLE == 0 {
            return false;
        }
        p = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

/// Unpacks bottom-level structure `d` with XG on the CPU, if XG is loaded
/// and every address it names is there: the bytes written.
///
/// # Safety
/// `d` is a description the title passed, its geometries readable.
unsafe fn rehydrate_on_cpu(d: &Desc) -> Option<usize> {
    const HEADER: u64 = 64;
    if !crate::xg::loaded() || d.inputs.kind != 1 || !mapped(d.source, HEADER, false) {
        return None;
    }
    // The packed header's node count is the unpacked structure's (XG
    // checks a destination against `(count + 1) * 64`).
    // SAFETY: checked mapped above.
    let nodes = unsafe { (d.source as *const u32).add(1).read_unaligned() };
    let len = (u64::from(nodes) + 1) * 64;
    // SAFETY: per the caller.
    for g in unsafe { geometries(&d.inputs) } {
        let ok = if g.kind == 0 {
            let (index_format, vertex_count, index_count) = (g.w[1] as u32, (g.w[2] >> 32) as u32, g.w[2] as u32);
            let index_bytes = match index_format {
                57 => 2,
                42 => 4,
                _ => 0,
            };
            mapped(g.w[4], u64::from(vertex_count) * g.w[5].max(12), false)
                && (index_bytes == 0 || mapped(g.w[3], u64::from(index_count) * index_bytes, false))
                && (g.w[0] == 0 || mapped(g.w[0], 48, false))
        } else {
            mapped(g.w[1], g.w[0] * g.w[2].max(24), false)
        };
        if !ok {
            return None;
        }
    }
    // Our write into title memory: its guarded blocks opened first, then told.
    svi_gpu::kernel_will_write(d.dest as usize, len as usize);
    if !mapped(d.dest, len, true) {
        return None;
    }
    // SAFETY: every address the description names was found mapped.
    let hr = unsafe { crate::xg::decompress_bvh((d as *const Desc).cast()) }?;
    svi_gpu::title_memory_written(d.dest as usize, len as usize, false);
    (hr >= 0).then_some(len as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_d3d12_h() {
        assert_eq!(size_of::<Inputs>(), 24);
        assert_eq!(size_of::<Desc>(), 48);
        assert_eq!(size_of::<Postbuild>(), 16);
        assert_eq!(size_of::<Batched2>(), 80);
        assert_eq!(size_of::<Geometry>(), 56);
        assert_eq!(size_of::<Prebuild>(), 24);
    }

    #[test]
    fn only_the_four_methods_are_wrapped() {
        assert!(wrap("??1XboxBvhBuilder@@QEAA@XZ", 1).is_none());
        assert!(wrap(COPY, 0x1234).is_some());
        assert_eq!(ORIGINAL[1].load(Relaxed), 0x1234);
    }
}
