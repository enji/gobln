use std::hint::black_box;

const N: usize = 10;

fn main() {
    let n = black_box(N);
    let mut perm = vec![0i32; n];
    let mut perm1: Vec<i32> = (0..n as i32).collect();
    let mut count = vec![0i32; n];

    let mut max_flips = 0i32;
    let mut perm_count = 0i64;
    let mut checksum = 0i64;
    let mut r = n;

    loop {
        while r != 1 {
            count[r - 1] = r as i32;
            r -= 1;
        }

        perm.copy_from_slice(&perm1);
        let mut flips = 0i32;
        loop {
            let k = perm[0] as usize;
            if k == 0 {
                break;
            }
            let half = (k + 1) / 2;
            for lo in 0..half {
                let hi = k - lo;
                perm.swap(lo, hi);
            }
            flips += 1;
        }

        if flips > max_flips {
            max_flips = flips;
        }
        if perm_count % 2 == 0 {
            checksum += flips as i64;
        } else {
            checksum -= flips as i64;
        }

        loop {
            if r == n {
                println!("{checksum}");
                println!("Pfannkuchen({n}) = {max_flips}");
                return;
            }
            let p0 = perm1[0];
            for i in 0..r {
                perm1[i] = perm1[i + 1];
            }
            perm1[r] = p0;
            count[r] -= 1;
            if count[r] > 0 {
                break;
            }
            r += 1;
        }
        perm_count += 1;
    }
}
