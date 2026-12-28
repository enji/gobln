use std::hint::black_box;

const N: usize = 2000;

#[inline]
fn eval_a(i: usize, j: usize) -> f64 {
    let ij = i + j;
    1.0 / (((ij * (ij + 1)) / 2 + i + 1) as f64)
}

fn eval_a_times_u(u: &[f64], au: &mut [f64]) {
    let n = u.len();
    for i in 0..n {
        let mut s = 0.0;
        for j in 0..n {
            s += eval_a(i, j) * u[j];
        }
        au[i] = s;
    }
}

fn eval_at_times_u(u: &[f64], atu: &mut [f64]) {
    let n = u.len();
    for i in 0..n {
        let mut s = 0.0;
        for j in 0..n {
            s += eval_a(j, i) * u[j];
        }
        atu[i] = s;
    }
}

fn eval_ata_times_u(u: &[f64], tmp: &mut [f64], out: &mut [f64]) {
    eval_a_times_u(u, tmp);
    eval_at_times_u(tmp, out);
}

fn main() {
    let n = black_box(N);
    let mut u = vec![1.0f64; n];
    let mut v = vec![0.0f64; n];
    let mut t = vec![0.0f64; n];
    for _ in 0..10 {
        eval_ata_times_u(&u, &mut t, &mut v);
        eval_ata_times_u(&v, &mut t, &mut u);
    }
    let mut vbv = 0.0;
    let mut vv = 0.0;
    for i in 0..n {
        vbv += u[i] * v[i];
        vv += v[i] * v[i];
    }
    println!("{:.9}", (vbv / vv).sqrt());
}
