let n_default = 10_000_000

let () =
  let n = Sys.opaque_identity n_default in
  let flags = Bytes.make (n + 1) '\001' in
  Bytes.set flags 0 '\000';
  Bytes.set flags 1 '\000';
  let p = ref 2 in
  while !p * !p <= n do
    if Bytes.get flags !p <> '\000' then begin
      let j = ref (!p * !p) in
      while !j <= n do
        Bytes.set flags !j '\000';
        j := !j + !p
      done
    end;
    incr p
  done;
  let count = ref 0 in
  for i = 2 to n do
    if Bytes.get flags i <> '\000' then incr count
  done;
  Printf.printf "%d\n" !count
