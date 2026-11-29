//! Compile an ACR look into sampled working-space cubes once, on import.
use grainy_cms::{convert, profile, rgb_profile, Profile, TransferFunction};
use grainy_colorgrade::lut::Lut;
use grainy_raw::dcp::{self, Table};
use ndarray::{Array3, Axis, Zip};
use std::fmt::Write;

fn u32_at(data: &[u8], at: usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(data.get(at..at + 4).ok_or("Truncated table")?.try_into().unwrap()))
}

fn look(data: &[u8]) -> Result<(Table, i32), String> {
    let version = u32_at(data, 4)?;
    if u32_at(data, 0)? != 0 || !matches!(version, 1 | 2) {
        return Err("Unsupported look table version".into());
    }
    let h = u32_at(data, 8)? as usize;
    let s = u32_at(data, 12)? as usize;
    let v = u32_at(data, 16)? as usize;
    if !(1..=360).contains(&h) || !(2..=256).contains(&s) || !(1..=256).contains(&v) || h * s * v > 250000 {
        return Err("Invalid look table dimensions".into());
    }
    let end = 20 + h * s * v * 12;
    let encoding = u32_at(data, end)? as i32;
    let values = data[20..end].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64).collect();
    Ok((Table { dims: [v, h, s], data: values, double: false }, encoding))
}

fn table_profile(primaries: u32, gamma: u32) -> Result<Profile, String> {
    let (white, prim) = match primaries {
        0 => ([0.3457, 0.3585], [0.7347, 0.2653, 0.1596, 0.8404, 0.0366, 0.0001]),
        1 => ([0.3127, 0.329], [0.64, 0.33, 0.30, 0.60, 0.15, 0.06]),
        2 => ([0.3127, 0.329], [0.64, 0.33, 0.21, 0.71, 0.15, 0.06]),
        3 => ([0.3127, 0.329], [0.68, 0.32, 0.265, 0.69, 0.15, 0.06]),
        4 => ([0.3127, 0.329], [0.708, 0.292, 0.17, 0.797, 0.131, 0.046]),
        _ => return Err("Unsupported RGB primaries".into()),
    };
    let table;
    let transfer = match gamma {
        0 => TransferFunction::Gamma(1.),
        1 | 4 => {
            table = if gamma == 1 {
                grainy_cms::srgb_transfer_table()
            } else {
                (0..=65535)
                    .map(|i| {
                        let v = i as f32 / 65535.;
                        if v < 0.08145 {
                            v / 4.5
                        } else {
                            ((v + 0.0993) / 1.0993).powf(1. / 0.45)
                        }
                    })
                    .collect()
            };
            TransferFunction::Table(&table)
        }
        2 => TransferFunction::Gamma(1.8),
        3 => TransferFunction::Gamma(2.2),
        _ => return Err("Unsupported RGB transfer function".into()),
    };
    rgb_profile(Some(white), Some(prim), transfer).map_err(|e| e.to_string())
}

struct Rgb {
    table: Lut,
    profile: Profile,
}

fn rgb(data: &[u8]) -> Result<Rgb, String> {
    if u32_at(data, 0)? != 1 || u32_at(data, 4)? != 1 {
        return Err("Unsupported RGB table version".into());
    }
    let dims = u32_at(data, 8)?;
    let n = u32_at(data, 12)? as usize;
    if !matches!(dims, 1 | 3) || !(2..=128).contains(&n) {
        return Err("Invalid RGB table dimensions".into());
    }
    let rows = n.pow(dims);
    let tail = 16 + 6 * rows;
    let primaries = u32_at(data, tail)?;
    let gamma = u32_at(data, tail + 4)?;
    let gamut = u32_at(data, tail + 8)?;
    if gamut > 1 {
        return Err("Unsupported RGB gamut mapping".into());
    }
    let grid = |index| ((index * 65535 + (n - 1) / 2) / (n - 1)) as u16;
    let sample = |i: usize, c: usize, axis: usize| {
        let pos = 16 + i * 6 + c * 2;
        u16::from_le_bytes([data[pos], data[pos + 1]]).wrapping_add(grid(axis)) as f32 / 65535.
    };
    let mut samples = Vec::with_capacity(n * n * n);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let index = (r * n + g) * n + b;
                samples.push(std::array::from_fn(|c| {
                    let axis = [r, g, b][c];
                    sample(if dims == 1 { axis } else { index }, c, axis)
                }));
            }
        }
    }
    Ok(Rgb { table: Lut { size: n, min: [0.; 3], max: [1.; 3], samples }, profile: table_profile(primaries, gamma)? })
}

pub(super) fn cubes(xml: &str) -> Result<(String, String), String> {
    let tables = grainy_adobe::creative::tables(xml)?;
    let unpack = grainy_codecs::big_table::decode;
    let look = tables.look.as_deref().map(|text| look(&unpack(text)?)).transpose()?;
    let rgb = tables.rgb.as_deref().map(|text| rgb(&unpack(text)?)).transpose()?;
    const N: usize = 33;
    let grid =
        Array3::from_shape_fn((1, N * N * N, 3), |(_, i, c)| ((i / N.pow(c as u32)) % N) as f32 / (N - 1) as f32);
    let linear = table_profile(0, 0)?;
    let bake = |space| -> Result<String, String> {
        let working = profile(space).map_err(|e| e.to_string())?;
        let mut a = grid.clone();
        if let Some((table, encoding)) = &look {
            a = convert(&a, &working, &linear).map_err(|e| e.to_string())?;
            a = dcp::table_map(&a, table, *encoding).map_err(|e| e.to_string())?;
            a = convert(&a, &linear, &working).map_err(|e| e.to_string())?;
        }
        if let Some(rgb) = &rgb {
            let mut p = convert(&a, &working, &rgb.profile).map_err(|e| e.to_string())?;
            Zip::from(p.lanes_mut(Axis(2))).par_for_each(|mut v| {
                let input = [v[0], v[1], v[2]];
                let mapped = rgb.table.sample(input);
                for c in 0..3 {
                    v[c] += (mapped[c] - input[c]) * tables.rgb_amount;
                }
            });
            a = convert(&p, &rgb.profile, &working).map_err(|e| e.to_string())?;
        }
        let mut out = format!("LUT_3D_SIZE {N}\n");
        for pixel in a.lanes(Axis(2)) {
            writeln!(out, "{} {} {}", pixel[0], pixel[1], pixel[2]).unwrap();
        }
        Ok(out)
    };
    Ok((bake("sRGB")?, bake("Luma Wide")?))
}

#[test]
fn embedded_look_and_rgb_payloads_swap_red_and_blue() {
    let xml = r#"<x xmlns:c="http://ns.adobe.com/camera-raw-settings/1.0/"
    c:LookTable="00000000000000000000000000000001"
    c:RGBTable="00000000000000000000000000000002"
    c:Table_00000000000000000000000000000001="M0000KZk$u}gwKGjMAj4lLuC58PZ00Y}2T0"
    c:Table_00000000000000000000000000000002="71000OcImwBRLy1{X$/wfYba%xH`+29PRG-7:t-+:gZC3y/0-u]E2"/>"#;
    let (cube, _) = cubes(xml).unwrap();
    let mapped = Lut::parse(&cube).unwrap().sample([0.8, 0.4, 0.2]);
    for (actual, expected) in mapped.into_iter().zip([0.2, 0.4, 0.8]) {
        assert!((actual - expected).abs() < 0.001, "{mapped:?}");
    }
}
