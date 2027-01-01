//! One-off generator for the MightyClicker icon set.
//!
//! Rebuild PNG and ICO assets with cargo run --release -p mc-icon-gen.

use std::io::BufWriter;
use std::path::Path;

// A single forward-leaning M, with sharp angled terminals.
// Coordinates are in the same 16-unit square at every output resolution.
const M: &[(f32, f32)] = &[
    (1.3, 13.2),
    (5.0, 3.4),
    (7.4, 3.0),
    (8.3, 7.0),
    (12.2, 2.9),
    (15.0, 2.4),
    (10.9, 12.5),
    (7.8, 13.3),
    (10.2, 7.8),
    (6.9, 11.0),
    (6.0, 7.3),
    (4.4, 12.4),
];

fn point_in_poly(x: f32, y: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if ((yi > y) != (yj > y)) && (x < (xj - xi) * (y - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn render(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size * size * 4);
    const SS: usize = 6;
    for y in 0..size {
        for x in 0..size {
            let mut rgb = [0.0; 3];
            let mut count = 0;
            for dy in 0..SS {
                for dx in 0..SS {
                    let unit = 16.0 / (size * SS) as f32;
                    let u = (x * SS + dx) as f32 * unit + unit / 2.0;
                    let v = (y * SS + dy) as f32 * unit + unit / 2.0;
                    let r = ((u - 8.0).abs() - 4.3)
                        .max(0.0)
                        .hypot(((v - 8.0).abs() - 4.3).max(0.0));
                    if r > 3.7 {
                        continue;
                    }
                    let t = u / 16.0;
                    let pink = [255.0, 42.0 + 24.0 * t, 68.0 + 130.0 * t];
                    let color = if point_in_poly(u, v, M) {
                        let amount = ((v + u * 0.22 - 7.2) / 5.0).clamp(0.0, 1.0);
                        pink.map(|c| 255.0 + (c - 255.0) * amount)
                    } else if point_in_poly(u - 0.15, v - 0.68, M) || r > 3.32 {
                        pink
                    } else {
                        [25.0 + v, 12.0, 27.0 + u]
                    };
                    count += 1;
                    for k in 0..3 {
                        rgb[k] += color[k];
                    }
                }
            }
            out.extend(rgb.map(|c| (c / count.max(1) as f32).round() as u8));
            out.push((255 * count / (SS * SS)) as u8);
        }
    }
    out
}

fn encode_png(size: usize, rgba: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = BufWriter::new(&mut buf);
        let mut enc = png::Encoder::new(&mut w, size as u32, size as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(rgba).unwrap();
    }
    buf
}

fn write_ico(path: &Path, images: &[(u8, Vec<u8>)]) -> std::io::Result<()> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (dim, data) in images {
        out.push(*dim); // width (0 = 256)
        out.push(*dim); // height
        out.push(0); // colors
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += data.len();
    }
    for (_, data) in images {
        out.extend_from_slice(data);
    }
    std::fs::write(path, out)
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).unwrap();

    let sizes = [16usize, 24, 32, 48, 64, 128, 256];
    let mut entries = Vec::new();
    for &sz in &sizes {
        let rgba = render(sz);
        let png = encode_png(sz, &rgba);
        if sz == 256 {
            std::fs::write(assets.join("icon-256.png"), &png).unwrap();
        }
        if sz == 16 {
            std::fs::write(assets.join("icon-16.png"), &png).unwrap();
        }
        let dim = if sz == 256 { 0u8 } else { sz as u8 };
        entries.push((dim, png));
    }
    write_ico(&assets.join("mighty-clicker.ico"), &entries).unwrap();
    println!("Wrote {}", assets.join("mighty-clicker.ico").display());
    println!("Wrote {}", assets.join("icon-256.png").display());
}
