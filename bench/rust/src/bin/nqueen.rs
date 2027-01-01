const N: i64 = 13;

fn solve(remaining: i64, all: u64, cols: u64, diag1: u64, diag2: u64) -> i64 {
    if cols == all {
        1
    } else if remaining > 0 {
        let mut avail = all & !(cols | diag1 | diag2);
        let mut acc = 0;
        for _ in 0..remaining {
            if avail == 0 {
                break;
            }
            let bit = avail & avail.wrapping_neg();
            avail -= bit;
            acc += solve(
                remaining - 1,
                all,
                cols | bit,
                (diag1 | bit) << 1,
                (diag2 | bit) >> 1,
            );
        }
        acc
    } else {
        0
    }
}

fn nqueen(n: i64) -> i64 {
    let all = (1u64 << (n as u64)) - 1;
    solve(n, all, 0, 0, 0)
}

fn main() {
    let count = nqueen(N);
    println!("{count}");
}
