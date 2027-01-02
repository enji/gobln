struct SoaBodies {
    x: Vec<f32>,
    y: Vec<f32>,
    vx: Vec<f32>,
    vy: Vec<f32>,
}

#[inline(never)]
fn step_bodies(s: &mut SoaBodies, eps: f32, dt: f32, k: f32) {
    let n = s.x.len();
    for i in 0..n {
        let x = s.x[i];
        let y = s.y[i];
        let vx = s.vx[i];
        let _vy = s.vy[i];
        let r2 = x.mul_add(x, y.mul_add(y, eps));
        let inv_r = if r2 > eps { 1.0f32 / r2.sqrt() } else { 0.0f32 };
        let inv_r3 = inv_r * inv_r * inv_r;
        let ax = k * x * inv_r3;
        s.vx[i] = ax.mul_add(dt, vx);
    }
}

#[inline(never)]
fn checksum(s: &SoaBodies) -> f32 {
    s.vx.iter()
        .zip(s.x.iter())
        .map(|(vx, x)| vx.mul_add(*vx, *x))
        .sum()
}

fn main() {
    let n = 100_000usize;
    let eps = 0.0001f32;
    let dt = 0.01f32;
    let k = -1.0f32;
    let mut s = SoaBodies {
        x: Vec::with_capacity(n),
        y: Vec::with_capacity(n),
        vx: Vec::with_capacity(n),
        vy: Vec::with_capacity(n),
    };
    for i in 0..n {
        let fi = (i as f32) * 0.001f32 + 1.0f32;
        s.x.push(if i < 10 { 0.0f32 } else { fi });
        s.y.push(if i < 10 { 0.0f32 } else { fi * 0.75f32 + 0.5f32 });
        s.vx.push(if i < 10 { 0.5f32 } else { (i as f32) * 0.0001f32 });
        s.vy.push(if i < 10 { -0.25f32 } else { 0.0f32 });
    }
    for _ in 0..4000 {
        step_bodies(&mut s, eps, dt, k);
    }
    let sum = checksum(&s);
    println!("{} {} {} {}", s.vx[0], s.vx[50_000], s.vx[99_999], sum);
}
