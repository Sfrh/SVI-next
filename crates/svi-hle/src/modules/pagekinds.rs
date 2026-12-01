//! `SVI_GPU_ONLY` (after Op-lite/victory-scarlett c45b43e, GPL-3.0; its
//! coder G/K runtime half, trimmed): the title's own page-state table (F24)
//! for `svi_gpu::pagekinds`. Off unless the switch is set.
//!
//! The title (build 1.0.2.1; RVAs from the preferred base 0x140000000) keeps
//! a streaming region with a CPU view and a GPU view of the same pages, and a
//! u64 per 64 KiB page of it: bit 62 CPU-mapped, bit 63 GPU-mapped. A page
//! with bit 63 set and bit 62 clear is GPU-only. The globals are read live.
//! Another build (the mapping call's prologue differs) or an image too small
//! for the RVAs: nothing is registered, and the GPU side tracks as without
//! the switch. The source's meter (`SVI_PAGE_KINDS`) and its title-code
//! hooks (mapping call, texture-level alloc/free) are not ported.

use std::sync::OnceLock;

const PAGE: usize = 64 << 10;

/// The CPU view's base and bytes, the GPU view's base, the page state table.
const CPU_BASE: usize = 0x09e1_dac0;
const CPU_BYTES: usize = 0x09e1_dac8;
const GPU_BASE: usize = 0x09e1_dad0;
const STATE: usize = 0x071b_fb08;
/// The title's mapping call 0x1400f7c20: `push r14; push rsi; push rdi; push
/// rbx; sub rsp, 0x28`. Only read, to know the build.
const MAPPING: usize = 0x000f_7c20;
const MAPPING_PROLOGUE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];

/// The title's image if it is the build the RVAs are of (0: not, or not known yet).
fn image() -> usize {
    static IMAGE: OnceLock<usize> = OnceLock::new();
    *IMAGE.get_or_init(|| {
        let Some(base) = crate::runtime::main_image() else {
            return 0;
        };
        // SAFETY: the mapped image's headers and code: readable for as long
        // as the title runs; the size is checked before reading past them.
        let ok = unsafe {
            let pe = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
            let size = ((pe + 0x50) as *const u32).read_unaligned() as usize;
            size > CPU_BASE.max(GPU_BASE).max(STATE) + 8
                && std::slice::from_raw_parts((base + MAPPING) as *const u8, MAPPING_PROLOGUE.len()) == MAPPING_PROLOGUE
        };
        if ok {
            tracing::info!("SVI_GPU_ONLY: the title's page table (F24) is read from its image");
            base
        } else {
            tracing::warn!("SVI_GPU_ONLY: not the title build the F24 table is known for; the switch does nothing");
            0
        }
    })
}

fn global(rva: usize) -> usize {
    match image() {
        0 => 0,
        // SAFETY: a u64 of the title's mapped image (.data), inside it (checked).
        base => unsafe { ((base + rva) as *const usize).read_volatile() },
    }
}

/// The region: CPU-view base, bytes, GPU-view base, state table (0s until the
/// title set them).
fn region() -> (usize, usize, usize, usize) {
    (global(CPU_BASE), global(CPU_BYTES), global(GPU_BASE), global(STATE))
}

/// Which view of the region `at` lies in (0 CPU view, 1 GPU view) and its page index.
fn index_of(at: usize, r: (usize, usize, usize, usize)) -> Option<(u8, usize)> {
    let (cpu, bytes, gpu, _) = r;
    if bytes == 0 {
        return None;
    }
    if cpu != 0 && (cpu..cpu + bytes).contains(&at) {
        return Some((0, (at - cpu) / PAGE));
    }
    if gpu != 0 && (gpu..gpu + bytes).contains(&at) {
        return Some((1, (at - gpu) / PAGE));
    }
    None
}

/// The title's entry for page `index` (0 past the table).
fn entry(index: usize, r: (usize, usize, usize, usize)) -> u64 {
    if r.3 == 0 || index >= r.1 / PAGE {
        return 0;
    }
    // SAFETY: the title's table holds a u64 per page of the region.
    unsafe { ((r.3 + index * 8) as *const u64).read_volatile() }
}

/// Whether every 64 KiB page of `[at, at + len)` lies in the region and is
/// GPU-only by the title's table.
fn all_gpu_only(at: usize, len: usize) -> bool {
    let r = region();
    if len == 0 || r.3 == 0 {
        return false;
    }
    let end = at.saturating_add(len);
    let mut a = at / PAGE * PAGE;
    while a < end {
        match index_of(a, r) {
            Some((_, i)) if gpu_only(entry(i, r)) => {}
            _ => return false,
        }
        a += PAGE;
    }
    true
}

fn gpu_only(e: u64) -> bool {
    e >> 63 == 1 && e >> 62 & 1 == 0
}

/// For an address: 0 in the region's CPU view and CPU-unmapped by the title's
/// table, 1 CPU-mapped there, 2 in the GPU view, 3 outside the region.
fn cpu_view_state(at: usize) -> u8 {
    let r = region();
    match index_of(at, r) {
        Some((0, i)) => {
            if r.3 == 0 || i >= r.1 / PAGE {
                return 1;
            }
            u8::from(entry(i, r) >> 62 & 1 == 1)
        }
        Some(_) => 2,
        None => 3,
    }
}

/// The GPU side's answers (once, when the switch is on and the build known).
/// Called where the title allocates physical pages, before it maps any.
pub(crate) fn start() {
    static ONCE: OnceLock<()> = OnceLock::new();
    if svi_gpu::pagekinds::gpu_only_mode() == 0 {
        return;
    }
    ONCE.get_or_init(|| {
        if image() == 0 {
            return;
        }
        svi_gpu::pagekinds::set_runtime(svi_gpu::pagekinds::Runtime {
            gpu_only: all_gpu_only,
            cpu_view: cpu_view_state,
            our_views: super::xmem::section_windows,
            linear_views: super::xmem::linear_views,
        });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn gpu_only_is_bit_63_without_62() {
        assert!(super::gpu_only(1 << 63));
        assert!(!super::gpu_only(3 << 62));
        assert!(!super::gpu_only(1 << 62));
        assert!(!super::gpu_only(0));
        let r = (0x1000_0000, 4 * super::PAGE, 0x2000_0000, 0);
        assert_eq!(super::index_of(0x1000_0000 + super::PAGE, r), Some((0, 1)));
        assert_eq!(super::index_of(0x2000_0000 + 3 * super::PAGE, r), Some((1, 3)));
        assert_eq!(super::index_of(0x2000_0000 + 4 * super::PAGE, r), None);
    }
}
