let n_default = 2000

let eval_a i j =
  let ij = i + j in
  1.0 /. float_of_int ((ij * (ij + 1)) / 2 + i + 1)

let eval_a_times_u u au =
  let n = Array.length u in
  for i = 0 to n - 1 do
    let s = ref 0.0 in
    for j = 0 to n - 1 do
      s := !s +. eval_a i j *. u.(j)
    done;
    au.(i) <- !s
  done

let eval_at_times_u u atu =
  let n = Array.length u in
  for i = 0 to n - 1 do
    let s = ref 0.0 in
    for j = 0 to n - 1 do
      s := !s +. eval_a j i *. u.(j)
    done;
    atu.(i) <- !s
  done

let eval_ata_times_u u tmp out =
  eval_a_times_u u tmp;
  eval_at_times_u tmp out

let () =
  let n = Sys.opaque_identity n_default in
  let u = Array.make n 1.0 in
  let v = Array.make n 0.0 in
  let t = Array.make n 0.0 in
  for _ = 0 to 9 do
    eval_ata_times_u u t v;
    eval_ata_times_u v t u
  done;
  let vbv = ref 0.0 in
  let vv = ref 0.0 in
  for i = 0 to n - 1 do
    vbv := !vbv +. u.(i) *. v.(i);
    vv := !vv +. v.(i) *. v.(i)
  done;
  Printf.printf "%.9f\n" (sqrt (!vbv /. !vv))
