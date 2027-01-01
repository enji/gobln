let n_default = 13

let rec solve all cols diag1 diag2 =
  if cols = all then 1
  else
    let avail = ref (all land lnot (cols lor diag1 lor diag2)) in
    let total = ref 0 in
    while !avail <> 0 do
      let bit = !avail land (- !avail) in
      avail := !avail - bit;
      total := !total + solve all (cols lor bit) ((diag1 lor bit) lsl 1) ((diag2 lor bit) lsr 1)
    done;
    !total

let () =
  let n = Sys.opaque_identity n_default in
  let all = (1 lsl n) - 1 in
  let count = solve all 0 0 0 in
  Printf.printf "%d\n" count
