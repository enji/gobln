let min_depth = 4
let default_max_depth = 18

type tree =
  | Leaf
  | Node of tree * tree

let rec make_tree depth =
  if depth <= 0 then Leaf
  else Node (make_tree (depth - 1), make_tree (depth - 1))

let rec check_tree = function
  | Leaf -> 1
  | Node (left, right) -> 1 + check_tree left + check_tree right

let () =
  let max_depth = Sys.opaque_identity default_max_depth in
  let stretch_depth = max_depth + 1 in
  let stretch_check = check_tree (make_tree stretch_depth) in
  Printf.printf "stretch tree of depth %d\t check: %d\n" stretch_depth stretch_check;

  let long_lived_tree = make_tree max_depth in
  let depth = ref min_depth in
  while !depth <= max_depth do
    let d = !depth in
    let iterations = 1 lsl (max_depth - d + min_depth) in
    let total = ref 0 in
    for _ = 1 to iterations do
      total := !total + check_tree (make_tree d)
    done;
    Printf.printf "%d\t trees of depth %d\t check: %d\n" iterations d !total;
    depth := d + 2
  done;

  let long_check = check_tree long_lived_tree in
  Printf.printf "long lived tree of depth %d\t check: %d\n" max_depth long_check
