let n_default = 10

let () =
  let n = Sys.opaque_identity n_default in
  let perm = Array.make n 0 in
  let perm1 = Array.init n (fun i -> i) in
  let count = Array.make n 0 in
  let max_flips = ref 0 in
  let perm_count = ref 0 in
  let checksum = ref 0 in
  let r = ref n in
  let done_all = ref false in
  while not !done_all do
    while !r <> 1 do
      count.(!r - 1) <- !r;
      decr r
    done;
    Array.blit perm1 0 perm 0 n;
    let flips = ref 0 in
    let k = ref perm.(0) in
    while !k <> 0 do
      let half = (!k + 1) / 2 in
      for lo = 0 to half - 1 do
        let hi = !k - lo in
        let tmp = perm.(lo) in
        perm.(lo) <- perm.(hi);
        perm.(hi) <- tmp
      done;
      incr flips;
      k := perm.(0)
    done;
    if !flips > !max_flips then max_flips := !flips;
    if !perm_count land 1 = 0 then checksum := !checksum + !flips
    else checksum := !checksum - !flips;
    let next = ref false in
    while (not !next) && (not !done_all) do
      if !r = n then
        done_all := true
      else begin
        let p0 = perm1.(0) in
        for i = 0 to !r - 1 do
          perm1.(i) <- perm1.(i + 1)
        done;
        perm1.(!r) <- p0;
        count.(!r) <- count.(!r) - 1;
        if count.(!r) > 0 then next := true else incr r
      end
    done;
    if not !done_all then incr perm_count
  done;
  Printf.printf "%d\nPfannkuchen(%d) = %d\n" !checksum n !max_flips
