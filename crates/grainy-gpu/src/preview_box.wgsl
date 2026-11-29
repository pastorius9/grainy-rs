// Separable small-radius box filter used by the fit preview's guided chroma filter.
// Keep the same ascending f32 accumulation in both axes as detail stages 0 and 1.
// Each workgroup also computes the horizontal sums for the rows needed at its edges.
var<workgroup> rows: array<vec3<f32>, 352>; // 16 columns x (16 + two 3-row borders)

fn reflect101(coord: i32, size: i32) -> u32 {
    if size <= 1 { return 0u; }
    let period = 2 * size - 2;
    let j = ((coord % period) + period) % period;
    return u32(min(j, period - j));
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) local: vec3<u32>) {
    let w = u32(p[0]);
    let h = u32(p[1]);
    let radius = i32(p[11]);
    let weight = table[0].x;
    let group_y = i32(id.y - local.y);
    let scalar = p[31] == 3.0;
    for (var row = local.y; row < 16u + 2u * u32(radius); row += 16u) {
        let y = reflect101(group_y + i32(row) - radius, i32(h));
        var sum = vec3(0.0);
        if id.x < w {
            let interior = id.x >= u32(radius) && id.x + u32(radius) < w;
            for (var k = -radius; k <= radius; k++) {
                var x = u32(i32(id.x) + k);
                if !interior { x = reflect101(i32(id.x) + k, i32(w)); }
                let index = (y * w + x) * 3u;
                if scalar { sum.x += source[index] * weight; }
                else { sum += load_rgb(index) * weight; }
            }
        }
        rows[row * 16u + local.x] = sum;
    }
    workgroupBarrier();
    if id.x < w && id.y < h {
        var sum = vec3(0.0);
        for (var row = local.y; row <= local.y + 2u * u32(radius); row++) {
            sum += rows[row * 16u + local.x] * weight;
        }
        let index = (id.y * w + id.x) * 3u;
        if scalar { output[index] = sum.x; }
        else { store_rgb(index, sum); }
    }
}
