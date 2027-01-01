let n = 13

let rec solve remaining all cols diag1 diag2 =
  if cols = all then 1
  else if remaining > 0 then
    let available = all land lnot (cols lor diag1 lor diag2) in
    let rec loop i avail acc =
      if i >= remaining || avail = 0 then acc
      else
        let bit = avail land (-avail) in
        let next_avail = avail - bit in
        let sub =
          solve (remaining - 1) all (cols lor bit) ((diag1 lor bit) lsl 1)
            ((diag2 lor bit) lsr 1)
        in
        loop (i + 1) next_avail (acc + sub)
    in
    loop 0 available 0
  else 0

let nqueen size =
  let all = (1 lsl size) - 1 in
  solve size all 0 0 0

let () =
  let count = nqueen n in
  Printf.printf "%d\n" count
