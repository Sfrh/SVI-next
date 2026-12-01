//! Legacy geometry programs against a reference with known semantics: the
//! voxelizing GS of `docs/gs-translation.md`, compiled with the GDK's
//! `xdxc` (not in the repository: `SVI_GS_REFERENCE`, else
//! `%LOCALAPPDATA%\svi\xdxc-work\gs.cso`; skipped without it).
//!
//! ```hlsl
//! [maxvertexcount(3)]
//! void GSMain(triangle VSOut i[3], inout TriangleStream<GSOut> s) {
//!     float3 f = abs(cross(i[1].pos.xyz - i[0].pos.xyz, i[2].pos.xyz - i[0].pos.xyz));
//!     uint axis = f.x > f.y && f.x > f.z ? 0 : (f.y > f.z ? 1 : 2);
//!     for (uint k = 0; k < 3; k++) {   // position projected along the axis
//!         o.pos = axis == 0 ? float4(p.yz, 0, 1) : axis == 1 ? float4(p.xz, 0, 1) : float4(p.xy, 0, 1);
//!         o.n = i[k].n; o.uv = i[k].uv; o.axis = axis; s.Append(o);
//!     }
//! }
//! ```

use super::bitcode::{Attr, Term};
use super::container::SigElement;
use super::shader::Shader;
use super::{HostShader, signature};
use crate::dxbc::{Container, FourCC};
use crate::native::HwStage;

fn reference() -> Option<Vec<u8>> {
    let path = std::env::var_os("SVI_GS_REFERENCE").map(std::path::PathBuf::from).or_else(|| {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(std::path::Path::new(&local).join("svi/xdxc-work/gs.cso"))
    })?;
    std::fs::read(path).ok()
}

fn sig(dxil: &[u8], fourcc: FourCC) -> Vec<SigElement> {
    let c = Container::parse(dxil).unwrap();
    signature(c.part(fourcc).unwrap().data).unwrap()
}

fn host(stage: HwStage, s: Shader) -> HostShader {
    HostShader {
        stage,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        marks_writes: true,
        root_indexed_views: Vec::new(),
    }
}

/// The translated program is a geometry shader of the reference's
/// signatures and vertex count, which the validator accepts.
#[test]
fn the_reference_geometry_program_translates() {
    let Some(container) = reference() else {
        eprintln!("no xdxc reference; skipped");
        return;
    };
    let gs = super::translate_plain(&container).unwrap();
    assert_eq!(gs.stage, HwStage::Gs);
    assert!(gs.user_data.is_empty() && gs.root_cbvs.is_empty());
    let c = Container::parse(&gs.dxil).unwrap();
    // Geometry (2), shader model 6.6; triangles in, strips out, 3 vertices.
    assert_eq!(c.part(FourCC::DXIL).unwrap().data[..4], [0x66, 0, 2, 0]);
    let psv = c.part(FourCC::PSV0).unwrap().data;
    assert_eq!(psv[4..17], [3, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 1]);
    assert_eq!(psv[28..32], [2, 0, 3, 0]);
    let names = |f| sig(&gs.dxil, f).into_iter().map(|e| (e.name, e.row)).collect::<Vec<_>>();
    assert_eq!(names(FourCC::ISG1), [("SV_Position".into(), Some(0)), ("NORMAL".into(), Some(1)), ("TEXCOORD".into(), Some(2))]);
    assert_eq!(names(FourCC::OSG1).len(), 4);
    #[cfg(windows)]
    if let Ok(mut v) = super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
        v.validate(&mut gs.dxil.clone()).unwrap();
    }
}

/// A triangle standing in the plane x = 0.3 (seen edge-on as it comes, it
/// would cover no texel) is projected along x by the translated program:
/// the upper-left half of the target, with the interpolated uv and axis 0.
#[test]
#[cfg(windows)]
fn the_reference_geometry_program_projects_along_the_dominant_axis() {
    use super::host::{Draw, Host};
    let Some(container) = reference() else {
        eprintln!("no xdxc reference; skipped");
        return;
    };
    let Ok(h) = Host::new(false) else {
        eprintln!("no SM 6.6 device; skipped");
        return;
    };
    let gs = super::translate_plain(&container).unwrap();
    let (gs_in, gs_out) = (sig(&gs.dxil, FourCC::ISG1), sig(&gs.dxil, FourCC::OSG1));

    // Vertex: POSITION (float4) and TEXCOORD (float4) in; the program's
    // inputs out (position, normal = TEXCOORD.xyz, uv = TEXCOORD.xy).
    let input = |name: &str, row| SigElement {
        name: name.into(),
        index: 0,
        kind: 0,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 15,
        half: false,
    };
    let mut vs = Shader::new(false);
    vs.inputs = vec![input("POSITION", 0), input("TEXCOORD", 1)];
    vs.outputs = gs_in.iter().map(|e| SigElement { usage: (1 << e.cols) - 1, ..e.clone() }).collect();
    let b = vs.entry;
    for (to, from) in [(0u32, 0u32), (1, 1), (2, 1)] {
        for col in 0..vs.outputs[to as usize].cols {
            let args = [vs.m.i32(from), vs.m.i32(0), vs.m.i8(col), vs.m.undef(vs.t.i32)];
            let v = vs.op(b, "loadInput.f32", Attr::ReadNone, vs.t.f32, 4, &args);
            let args = [vs.m.i32(to), vs.m.i32(0), vs.m.i8(col), v];
            vs.op(b, "storeOutput.f32", Attr::NoUnwind, vs.t.void, 5, &args);
        }
    }
    vs.m.terminate(b, Term::Ret);

    // Pixel: (uv, axis, 1) from the program's outputs.
    let mut ps = Shader::new(true);
    ps.inputs = gs_out.iter().map(|e| SigElement { usage: 0, ..e.clone() }).collect();
    let uv = ps.inputs.iter().position(|e| e.name == "TEXCOORD").unwrap();
    let axis = ps.inputs.iter().position(|e| e.name == "AXIS").unwrap();
    ps.inputs[uv].usage = 3;
    ps.inputs[axis].usage = 1;
    ps.outputs = vec![SigElement { name: "SV_Target".into(), kind: 16, usage: 15, ..input("SV_Target", 0) }];
    let b = ps.entry;
    let mut out = Vec::new();
    for col in 0..2 {
        let args = [ps.m.i32(uv as u32), ps.m.i32(0), ps.m.i8(col), ps.m.undef(ps.t.i32)];
        out.push(ps.op(b, "loadInput.f32", Attr::ReadNone, ps.t.f32, 4, &args));
    }
    let args = [ps.m.i32(axis as u32), ps.m.i32(0), ps.m.i8(0), ps.m.undef(ps.t.i32)];
    let a = ps.op(b, "loadInput.i32", Attr::ReadNone, ps.t.i32, 4, &args);
    out.push(ps.m.cast(b, super::bitcode::Cast::UiToFp, a, ps.t.f32));
    out.push(ps.m.f32(1.0f32.to_bits()));
    for (col, v) in out.into_iter().enumerate() {
        let args = [ps.m.i32(0), ps.m.i32(0), ps.m.i8(col as u8), v];
        ps.op(b, "storeOutput.f32", Attr::NoUnwind, ps.t.void, 5, &args);
    }
    ps.m.terminate(b, Term::Ret);
    let (vs, ps) = (host(HwStage::Vs, vs), host(HwStage::Ps, ps));
    if let Ok(mut v) = super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
        v.validate(&mut vs.dxil.clone()).unwrap();
        v.validate(&mut ps.dxil.clone()).unwrap();
    }

    let root = h.root_signature(&vs, &ps).unwrap();
    // (x, y, z) and uv; on the screen (y, z).
    let vertex = |p: [f32; 3], uv: [f32; 2]| [p[0], p[1], p[2], 1.0, uv[0], uv[1], 0.0, 0.0];
    let vertices = [
        vertex([0.3, -1.0, 1.0], [0.0, 0.0]),
        vertex([0.3, 1.0, 1.0], [1.0, 0.0]),
        vertex([0.3, -1.0, -1.0], [0.0, 1.0]),
    ]
    .concat();
    let draw = |gs: &[u8]| {
        let pso = h.pipeline_with_gs(&root, &vs.dxil, Some(gs), &ps.dxil).unwrap();
        let d = Draw {
            roots: Vec::new(),
            textures: &[],
            samplers: &[],
            vertices: &vertices,
            stride: 32,
            size: (8, 8),
            mesh_groups: 0,
        };
        h.draw(&root, &pso, &d).unwrap()
    };
    let texels = draw(&gs.dxil);
    let mut inside = 0;
    for (i, t) in texels.iter().enumerate() {
        let (x, y) = (((i % 8) as f32 + 0.5) / 4.0 - 1.0, 1.0 - ((i / 8) as f32 + 0.5) / 4.0);
        if (y - x).abs() < 0.1 {
            continue; // on the diagonal edge
        }
        let want = if y > x { [(x + 1.0) / 2.0, (1.0 - y) / 2.0, 0.0, 1.0] } else { [0.0; 4] };
        inside += usize::from(y > x);
        assert!(t.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4), "texel {i} is {t:?}, not {want:?}");
    }
    assert!(inside >= 24);
}
