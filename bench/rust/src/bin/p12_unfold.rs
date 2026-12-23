use std::hint::black_box;

const REPEAT: i64 = 10;
const TARGET: i64 = 500;

fn count_divisors(n: i64) -> i64 {
    let mut cnt = 0i64;
    let mut d = 1i64;
    while d * d <= n {
        if n % d == 0 {
            if d * d == n {
                cnt += 1;
            } else {
                cnt += 2;
            }
        }
        d += 1;
    }
    cnt
}

fn solve_once(target: i64) -> i64 {
    std::iter::successors(Some((1i64, 1i64)), |&(acc, k)| {
        let nk = k + 1;
        Some((acc + nk, nk))
    })
    .map(|(acc, _)| acc)
    .find(|&t| count_divisors(t) > target)
    .unwrap_or(0)
}

fn main() {
    let mut last = 0i64;
    let mut total = 0i64;
    for _ in 0..REPEAT {
        let ans = solve_once(black_box(TARGET));
        last = ans;
        total += ans;
    }
    println!("{last} {total}");
}
