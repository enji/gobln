use std::hint::black_box;

const N: usize = 10_000_000;

fn main() {
    let n = black_box(N);
    let mut flags = vec![1u8; n + 1];
    flags[0] = 0;
    flags[1] = 0;

    let mut p = 2;
    while p * p <= n {
        if flags[p] != 0 {
            let mut j = p * p;
            while j <= n {
                flags[j] = 0;
                j += p;
            }
        }
        p += 1;
    }

    let mut count = 0usize;
    for i in 2..=n {
        if flags[i] != 0 {
            count += 1;
        }
    }
    println!("{count}");
}
