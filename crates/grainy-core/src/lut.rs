//! IRIDAS/Adobe 3D cube. The red index varies fastest.
pub struct Lut {
    pub size: usize,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub samples: Vec<[f32; 3]>,
}

impl Lut {
    pub fn parse(text: &str) -> std::result::Result<Self, &'static str> {
        let mut lut = Self { size: 0, min: [0.; 3], max: [1.; 3], samples: Vec::new() };
        for line in text.trim_start_matches('\u{feff}').lines() {
            let body = line.split('#').next().unwrap_or("").trim();
            let mut words = body.split_whitespace();
            let Some(word) = words.next() else { continue };
            let triple = |v: &str| -> std::result::Result<[f32; 3], &'static str> {
                let mut fields = v.split_whitespace();
                let mut rgb = [0.; 3];
                for c in &mut rgb {
                    *c = fields
                        .next()
                        .and_then(|v| v.parse::<f32>().ok())
                        .filter(|n| n.is_finite())
                        .ok_or("Invalid cube value")?;
                }
                if fields.next().is_some() {
                    return Err("Invalid cube row");
                }
                Ok(rgb)
            };
            match word {
                "TITLE" => (),
                "LUT_3D_SIZE" if lut.size == 0 => {
                    lut.size = words
                        .next()
                        .and_then(|v| v.parse().ok())
                        .filter(|n| (2..=128).contains(n))
                        .ok_or("Cube size must be 2–128")?;
                    if words.next().is_some() {
                        return Err("Invalid cube size");
                    }
                }
                "DOMAIN_MIN" => lut.min = triple(body[word.len()..].trim())?,
                "DOMAIN_MAX" => lut.max = triple(body[word.len()..].trim())?,
                _ if lut.samples.len() < lut.size.pow(3) => lut.samples.push(triple(body)?),
                _ => return Err("Unexpected cube directive or sample"),
            }
        }
        if lut.size == 0 || lut.samples.len() != lut.size.pow(3) || (0..3).any(|c| lut.max[c] <= lut.min[c]) {
            return Err("Incomplete cube or invalid input domain");
        }
        Ok(lut)
    }

    pub fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
        let n = self.size;
        let coord: [f32; 3] = std::array::from_fn(|c| {
            ((rgb[c] - self.min[c]) / (self.max[c] - self.min[c])).clamp(0., 1.) * (n - 1) as f32
        });
        let lo = coord.map(|v| (v as usize).min(n - 2));
        let t: [f32; 3] = std::array::from_fn(|c| coord[c] - lo[c] as f32);
        let sample = |r: usize, g: usize, b: usize| self.samples[lo[0] + r + n * (lo[1] + g + n * (lo[2] + b))];
        let mix = |a: [f32; 3], b: [f32; 3], t| std::array::from_fn(|c| a[c] + (b[c] - a[c]) * t);
        let plane =
            |z| mix(mix(sample(0, 0, z), sample(1, 0, z), t[0]), mix(sample(0, 1, z), sample(1, 1, z), t[0]), t[1]);
        mix(plane(0), plane(1), t[2])
    }
}
