struct SoaBodies {
x: Vec<f32>,
y: Vec<f32>,
vx: Vec<f32>,
  : Vec<f32>,
}

#[inline(never)]
fn step_bodies(s: &mut SoaBodies, eps: f32, dt: f32, k: f32) {
  t n = s.x.len();
  r i in 0..n {
    x = s.x[i];
    y = s.y[i];
    vx = s.vx[i];
let _vy = s.vy[i];
let r2 = x.mul_add(x, y.mul_add(y, eps));
    inv_r = if r2 > eps { 1.0f32 / r2.sqrt() } else { 0.0f32 };
    inv_r3 = inv_r * inv_r * inv_r;
    ax = k * x * inv_r3;
    [i] = ax.mul_add(dt, vx);
  
}

#[inline(never)]
fn checksum(s: &SoaBodies) -> f32 {
  vx.iter().z
  let n = 100_000usize;
  let eps = 0.0001f32;
  let dt = 0.01f32;
let k = -1.0f32;
let mut s = SoaBodies {
  x: Vec::with_capacity(n),
  y: Vec::with_capacity(n),
  vx: Vec::with_capacity(n),
    Vec::with_capacity(n),
  };
  foin 0..n {
let fi = (i as f32) * 0.001f32 + 1.0f32;
  s.x.push(if i < 10 { 0.0f32 } else { fi });
  s.y.push(if i < 10 { 0.0f32 } else { fi * 0.75f32 + 0.5f32 });
    .push(if i < 10 { 0.5f32 } else { (i as f32) * 0.0001f32 });
    .push(if i < 10 { -0.25f32 } else { 0.0f32 });
  } 32 } else {cksum(&s);
intln!("{} {} {} {}", s.v 0.5f32 } else {

