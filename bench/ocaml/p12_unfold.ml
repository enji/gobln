let repeat = 10
let target = 500

let count_divisors n =
  let rec loop d cnt =
    let d2 = d * d in
    if d2 > n then cnt
    else if n mod d = 0 then
      if d2 = n then loop (d + 1) (cnt + 1)
      else loop (d + 1) (cnt + 2)
    else loop (d + 1) cnt
  in
  loop 1 0

let solve_once tgt =
  let triangles =
    Seq.unfold
      (fun (acc, k) ->
        let next = acc + k in
        Some (next, (next, k + 1)))
      (0, 1)
  in
  match Seq.find (fun t -> count_divisors t > tgt) triangles with
  | Some ans -> ans
  | None -> 0

let () =
  let last = ref 0 in
  let total = ref 0 in
  for _ = 1 to repeat do
    let ans = solve_once (Sys.opaque_identity target) in
    last := ans;
    total := !total + ans
  done;
  Printf.printf "%d %d\n" !last !total
