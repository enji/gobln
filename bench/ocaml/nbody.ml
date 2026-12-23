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

let offset_momentum bodies =
  let px = ref 0.0 in
  let py = ref 0.0 in
  let pz = ref 0.0 in
  for i = 0 to Array.length bodies - 1 do
    let b = bodies.(i) in
    px := !px +. b.vx *. b.mass;
    py := !py +. b.vy *. b.mass;
    pz := !pz +. b.vz *. b.mass
  done;
  let sun = bodies.(0) in
  bodies.(0) <-
    { sun with vx = -. !px /. solar_mass; vy = -. !py /. solar_mass; vz = -. !pz /. solar_mass }

let energy bodies =
  let n = Array.length bodies in
  let e = ref 0.0 in
  for i = 0 to n - 1 do
    let bi = bodies.(i) in
    e := !e +. 0.5 *. bi.mass *. (bi.vx *. bi.vx +. bi.vy *. bi.vy +. bi.vz *. bi.vz);
    for j = i + 1 to n - 1 do
      let bj = bodies.(j) in
      let dx = bi.x -. bj.x in
      let dy = bi.y -. bj.y in
      let dz = bi.z -. bj.z in
      let dist = sqrt (dx *. dx +. dy *. dy +. dz *. dz) in
      e := !e -. (bi.mass *. bj.mass) /. dist
    done
  done;
  !e

let advance bodies dt =
  let n = Array.length bodies in
  for i = 0 to n - 1 do
    for j = i + 1 to n - 1 do
      let bi = bodies.(i) in
      let bj = bodies.(j) in
      let dx = bi.x -. bj.x in
      let dy = bi.y -. bj.y in
      let dz = bi.z -. bj.z in
      let dsq = dx *. dx +. dy *. dy +. dz *. dz in
      let dist = sqrt dsq in
      let mag = dt /. (dsq *. dist) in
      bodies.(i) <-
        {
          bi with
          vx = bi.vx -. dx *. bj.mass *. mag;
          vy = bi.vy -. dy *. bj.mass *. mag;
          vz = bi.vz -. dz *. bj.mass *. mag;
        };
      bodies.(j) <-
        {
          bj with
          vx = bj.vx +. dx *. bi.mass *. mag;
          vy = bj.vy +. dy *. bi.mass *. mag;
          vz = bj.vz +. dz *. bi.mass *. mag;
        }
    done
  done;
  for i = 0 to n - 1 do
    let b = bodies.(i) in
    bodies.(i) <- { b with x = b.x +. dt *. b.vx; y = b.y +. dt *. b.vy; z = b.z +. dt *. b.vz }
  done

let () =
  let steps =
    if Array.length Sys.argv > 1 then int_of_string Sys.argv.(1) else default_steps
  in
  let bodies = initial_bodies () in
  offset_momentum bodies;
  let e0 = energy bodies in
  let dt = Sys.opaque_identity dt_default in
  for _ = 1 to steps do
    advance bodies dt
  done;
  let e1 = energy bodies in
  Printf.printf "%.9f\n%.9f\n" e0 e1
