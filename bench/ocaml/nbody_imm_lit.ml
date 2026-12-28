let pi = 3.141592653589793
let solar_mass = 4.0 *. pi *. pi
let days_per_year = 365.24
let dt_default = 0.01
let default_steps = 50_000_000

type body = {
  x : float;
  y : float;
  z : float;
  vx : float;
  vy : float;
  vz : float;
  mass : float;
}

let initial_bodies () =
  [|
    { x = 0.0; y = 0.0; z = 0.0; vx = 0.0; vy = 0.0; vz = 0.0; mass = solar_mass };
    {
      x = 4.84143144246472090e+00;
      y = -1.16032004402742839e+00;
      z = -1.03622044471123109e-01;
      vx = 1.66007664274403694e-03 *. days_per_year;
      vy = 7.69901118419740425e-03 *. days_per_year;
      vz = -6.90460016972063023e-05 *. days_per_year;
      mass = 9.54791938424326609e-04 *. solar_mass;
    };
    {
      x = 8.34336671824457987e+00;
      y = 4.12479856412430479e+00;
      z = -4.03523417114321381e-01;
      vx = -2.76742510726862411e-03 *. days_per_year;
      vy = 4.99852801234917238e-03 *. days_per_year;
      vz = 2.30417297573763929e-05 *. days_per_year;
      mass = 2.85885980666130812e-04 *. solar_mass;
    };
    {
      x = 1.28943695621391310e+01;
      y = -1.51111514016986312e+01;
      z = -2.23307578892655734e-01;
      vx = 2.96460137564761618e-03 *. days_per_year;
      vy = 2.37847173959480950e-03 *. days_per_year;
      vz = -2.96589568540237556e-05 *. days_per_year;
      mass = 4.36624404335156298e-05 *. solar_mass;
    };
    {
      x = 1.53796971148509165e+01;
      y = -2.59193146099879641e+01;
      z = 1.79258772950371181e-01;
      vx = 2.68067772490389322e-03 *. days_per_year;
      vy = 1.62824170038242295e-03 *. days_per_year;
      vz = -9.51592254519715870e-05 *. days_per_year;
      mass = 5.15138902046611451e-05 *. solar_mass;
    };
  |]

(* Pure immutable record + explicit 5-element array literal copy (no Array.init, no mutation) *)
let set_at a i v =
  match i with
  | 0 -> [| v; a.(1); a.(2); a.(3); a.(4) |]
  | 1 -> [| a.(0); v; a.(2); a.(3); a.(4) |]
  | 2 -> [| a.(0); a.(1); v; a.(3); a.(4) |]
  | 3 -> [| a.(0); a.(1); a.(2); v; a.(4) |]
  | _ -> [| a.(0); a.(1); a.(2); a.(3); v |]

let offset_momentum bodies =
  let rec loop i px py pz =
    if i >= Array.length bodies then (px, py, pz)
    else
      let b = bodies.(i) in
      loop (i + 1) (px +. b.vx *. b.mass) (py +. b.vy *. b.mass) (pz +. b.vz *. b.mass)
  in
  let px, py, pz = loop 0 0.0 0.0 0.0 in
  let sun = bodies.(0) in
  let sun2 =
    { sun with vx = -.px /. solar_mass; vy = -.py /. solar_mass; vz = -.pz /. solar_mass }
  in
  set_at bodies 0 sun2

let energy bodies =
  let n = Array.length bodies in
  let rec outer i e =
    if i >= n then e
    else
      let bi = bodies.(i) in
      let e1 = e +. 0.5 *. bi.mass *. (bi.vx *. bi.vx +. bi.vy *. bi.vy +. bi.vz *. bi.vz) in
      let rec inner j acc =
        if j >= n then acc
        else
          let bj = bodies.(j) in
          let dx = bi.x -. bj.x in
          let dy = bi.y -. bj.y in
          let dz = bi.z -. bj.z in
          let dist = sqrt (dx *. dx +. dy *. dy +. dz *. dz) in
          inner (j + 1) (acc -. (bi.mass *. bj.mass) /. dist)
      in
      outer (i + 1) (inner (i + 1) e1)
  in
  outer 0 0.0

let advance bodies dt =
  let n = Array.length bodies in
  let rec pair_j i j bs =
    if j >= n then bs
    else
      let bi = bs.(i) in
      let bj = bs.(j) in
      let dx = bi.x -. bj.x in
      let dy = bi.y -. bj.y in
      let dz = bi.z -. bj.z in
      let dsq = dx *. dx +. dy *. dy +. dz *. dz in
      let dist = sqrt dsq in
      let mag = dt /. (dsq *. dist) in
      let bi2 =
        {
          bi with
          vx = bi.vx -. dx *. bj.mass *. mag;
          vy = bi.vy -. dy *. bj.mass *. mag;
          vz = bi.vz -. dz *. bj.mass *. mag;
        }
      in
      let bj2 =
        {
          bj with
          vx = bj.vx +. dx *. bi.mass *. mag;
          vy = bj.vy +. dy *. bi.mass *. mag;
          vz = bj.vz +. dz *. bi.mass *. mag;
        }
      in
      let bs1 = set_at bs i bi2 in
      let bs2 = set_at bs1 j bj2 in
      pair_j i (j + 1) bs2
  in
  let rec pair_i i bs =
    if i >= n then bs else pair_i (i + 1) (pair_j i (i + 1) bs)
  in
  let rec pos_i i bs =
    if i >= n then bs
    else
      let b = bs.(i) in
      let b2 = { b with x = b.x +. dt *. b.vx; y = b.y +. dt *. b.vy; z = b.z +. dt *. b.vz } in
      pos_i (i + 1) (set_at bs i b2)
  in
  pos_i 0 (pair_i 0 bodies)

let () =
  let steps =
    if Array.length Sys.argv > 1 then int_of_string Sys.argv.(1) else default_steps
  in
  let b0 = offset_momentum (initial_bodies ()) in
  let e0 = energy b0 in
  let dt = Sys.opaque_identity dt_default in
  let rec step_loop k bs =
    if k >= steps then bs else step_loop (k + 1) (advance bs dt)
  in
  let bf = step_loop 0 b0 in
  let e1 = energy bf in
  Printf.printf "%.9f\n%.9f\n" e0 e1
