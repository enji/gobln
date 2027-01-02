use std::collections::{BTreeMap, HashMap, VecDeque};

const ROUNDS: i64 = 2000;

#[derive(Clone)]
struct Holder {
    _name: String,
    nums: Vec<i64>,
}

fn make_holder(tag: String, k: i64) -> Holder {
    Holder {
        _name: tag,
        nums: vec![k, k + 1, k + 2],
    }
}

fn round_vec(r: i64) -> i64 {
    let sbase = vec![
        format!("va_{r}"),
        format!("vb_{r}"),
        format!("vc_{r}"),
        format!("vd_{r}"),
    ];
    let mut srep = sbase.clone();
    srep[1] = format!("VB_NEW_{r}");
    let mut sapp = vec![format!("vh_{r}")];
    sapp.extend(sbase.iter().cloned());
    let det = srep[1..3].to_vec();

    let hbase = vec![
        make_holder(format!("ha_{r}"), r),
        make_holder(format!("hb_{r}"), r + 1),
    ];
    let mut hrep = hbase.clone();
    hrep[0] = make_holder(format!("HA_NEW_{r}"), r + 5);
    let mut happ = hbase;
    happ.push(make_holder(format!("hc_{r}"), r + 9));

    let ebase = vec![Some(format!("ea_{r}")), None, Some(format!("ec_{r}"))];
    let mut erep = ebase.clone();
    erep[0] = None;
    let mut eapp = ebase;
    eapp.push(Some(format!("ed_{r}")));
    let e0 = erep[2].as_ref().map_or(0, |s| s.len());
    ((sapp.len() + det.len() + hrep.len() + happ.len() + eapp.len() + e0) as i64) + hrep[0].nums[1]
}

fn round_map(r: i64) -> i64 {
    let mut m0: HashMap<String, String> = HashMap::new();
    for i in 0..16i64 {
        m0.insert(format!("mk_{r}_{i}"), format!("mv_{r}_{i}"));
    }
    let mut m1 = m0.clone();
    m1.insert(format!("mk_{r}_3"), format!("OVER_{r}"));
    let mut m2 = m1;
    m2.remove(&format!("mk_{r}_5"));
    let mut mcow = m0;
    mcow.insert(format!("mk_{r}_0"), format!("COW_{r}"));
    let mks: Vec<String> = m2.keys().cloned().collect();
    let mvs: Vec<String> = m2.values().cloned().collect();
    let ml = mks.len() + mvs.len() + mcow.len();

    let mut mh0: HashMap<String, Holder> = HashMap::new();
    for i in 0..8i64 {
        mh0.insert(
            format!("hk_{r}_{i}"),
            make_holder(format!("hv_{r}_{i}"), r + i),
        );
    }
    let mut mh1 = mh0.clone();
    mh1.insert(
        format!("hk_{r}_2"),
        make_holder(format!("hv_new_{r}"), r + 40),
    );
    let mut mh2 = mh1;
    mh2.remove(&format!("hk_{r}_4"));
    let mut mh_cow = mh0;
    mh_cow.insert(
        format!("hk_{r}_1"),
        make_holder(format!("hv_cow_{r}"), r + 90),
    );
    let hval = mh2.get(&format!("hk_{r}_2")).map_or(0, |h| h.nums[0]);
    (ml as i64) + (mh_cow.len() as i64) + hval
}

fn round_smap(r: i64) -> i64 {
    let mut sm0: BTreeMap<String, String> = BTreeMap::new();
    for i in 0..16i64 {
        sm0.insert(format!("sk_{r}_{i}"), format!("sv_{r}_{i}"));
    }
    let mut sm1 = sm0.clone();
    sm1.insert(format!("sk_{r}_3"), format!("SOVER_{r}"));
    let mut smcow = sm0;
    smcow.insert(format!("sk_{r}_0"), format!("SCOW_{r}"));
    let sks: Vec<String> = sm1.keys().cloned().collect();
    let smk = sm1.keys().next().map_or(0, |k| k.len());

    let mut sh0: BTreeMap<String, Holder> = BTreeMap::new();
    for i in 0..8i64 {
        sh0.insert(
            format!("sh_{r}_{i}"),
            make_holder(format!("shv_{r}_{i}"), r + i),
        );
    }
    let mut sh1 = sh0.clone();
    sh1.insert(
        format!("sh_{r}_2"),
        make_holder(format!("shv_new_{r}"), r + 30),
    );
    let mut sh_cow = sh0;
    sh_cow.insert(
        format!("sh_{r}_1"),
        make_holder(format!("shv_cow_{r}"), r + 70),
    );
    let sval = sh1.get(&format!("sh_{r}_2")).map_or(0, |h| h.nums[0]);
    ((sks.len() + smk + smcow.len() + sh_cow.len()) as i64) + sval
}

fn round_deque(r: i64) -> i64 {
    let mut d0 = VecDeque::new();
    d0.push_back(format!("ds_{r}"));
    let mut d1 = d0;
    for i in 0..16i64 {
        d1.push_back(format!("db_{r}_{i}"));
        let _ = d1.pop_front();
    }
    let mut d2 = d1;
    for i in 0..16i64 {
        d2.push_back(format!("dg_{r}_{i}"));
    }
    let mut d_cow = d2.clone();
    d_cow.push_front(format!("df_{r}"));
    let df = d_cow.front().map_or(0, |s| s.len());
    let db = d_cow.back().map_or(0, |s| s.len());
    let dm = d2.get(3).map_or(0, |s| s.len());

    let mut o0: VecDeque<Option<String>> = VecDeque::new();
    for i in 0..12i64 {
        let v = if i % 2 == 0 {
            Some(format!("do_{r}_{i}"))
        } else {
            None
        };
        o0.push_front(v);
    }
    let mut o1 = o0;
    let op = o1.pop_back();
    let ol = op.flatten().map_or(0, |s| s.len());
    (d2.len() + d_cow.len() + df + db + dm + o1.len() + ol) as i64
}

fn main() {
    let mut checksum = 0i64;
    for r in 0..ROUNDS {
        checksum += round_vec(r) + round_map(r) + round_smap(r) + round_deque(r);
    }
    println!("{checksum}");
}
