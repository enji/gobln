import std/num/float64
import std/os/env

val pi-val : float64 = 3.141592653589793
val solar-mass : float64 = 4.0 * pi-val * pi-val
val days-per-year : float64 = 365.24
val dt-default : float64 = 0.01
val default-steps : int = 50000000

struct body
  x    : float64
  y    : float64
  z    : float64
  vx   : float64
  vy   : float64
  vz   : float64
  mass : float64

fun initial-bodies() : vector<body>
  [
    Body(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, solar-mass),
    Body(
      4.84143144246472090e+00,
      -1.16032004402742839e+00,
      -1.03622044471123109e-01,
      1.66007664274403694e-03 * days-per-year,
      7.69901118419740425e-03 * days-per-year,
      -6.90460016972063023e-05 * days-per-year,
      9.54791938424326609e-04 * solar-mass
    ),
    Body(
      8.34336671824457987e+00,
      4.12479856412430479e+00,
      -4.03523417114321381e-01,
      -2.76742510726862411e-03 * days-per-year,
      4.99852801234917238e-03 * days-per-year,
      2.30417297573763929e-05 * days-per-year,
      2.85885980666130812e-04 * solar-mass
    ),
    Body(
      1.28943695621391310e+01,
      -1.51111514016986312e+01,
      -2.23307578892655734e-01,
      2.96460137564761618e-03 * days-per-year,
      2.37847173959480950e-03 * days-per-year,
      -2.96589568540237556e-05 * days-per-year,
      4.36624404335156298e-05 * solar-mass
    ),
    Body(
      1.53796971148509165e+01,
      -2.59193146099879641e+01,
      1.79258772950371181e-01,
      2.68067772490389322e-03 * days-per-year,
      1.62824170038242295e-03 * days-per-year,
      -9.51592254519715870e-05 * days-per-year,
      5.15138902046611451e-05 * solar-mass
    )
  ].vector

fun offset-momentum( bodies0 : vector<body> ) : exn vector<body>
  var bodies := bodies0
  var px := 0.0
  var py := 0.0
  var pz := 0.0
  val n = bodies.length
  for(0, n - 1) fn(i)
    val b = bodies[i]
    px := px + b.vx * b.mass
    py := py + b.vy * b.mass
    pz := pz + b.vz * b.mass
  val sun = bodies[0]
  bodies[0] := sun(vx = (0.0 - px) / solar-mass, vy = (0.0 - py) / solar-mass, vz = (0.0 - pz) / solar-mass)
  bodies

fun energy( bodies : vector<body> ) : exn float64
  var e := 0.0
  val n = bodies.length
  for(0, n - 1) fn(i)
    val bi = bodies[i]
    e := e + 0.5 * bi.mass * (bi.vx * bi.vx + bi.vy * bi.vy + bi.vz * bi.vz)
    for(i + 1, n - 1) fn(j)
      val bj = bodies[j]
      val dx = bi.x - bj.x
      val dy = bi.y - bj.y
      val dz = bi.z - bj.z
      val dist = sqrt(dx * dx + dy * dy + dz * dz)
      e := e - (bi.mass * bj.mass) / dist
  e

fun run-steps( bodies0 : vector<body>, dt : float64, steps : int ) : exn vector<body>
  var bodies := bodies0
  val n = bodies.length
  for(0, steps - 1) fn(_)
    for(0, n - 1) fn(i)
      for(i + 1, n - 1) fn(j)
        val bi = bodies[i]
        val bj = bodies[j]
        val dx = bi.x - bj.x
        val dy = bi.y - bj.y
        val dz = bi.z - bj.z
        val dsq = dx * dx + dy * dy + dz * dz
        val dist = sqrt(dsq)
        val mag = dt / (dsq * dist)
        bodies[i] := bi(
          vx = bi.vx - dx * bj.mass * mag,
          vy = bi.vy - dy * bj.mass * mag,
          vz = bi.vz - dz * bj.mass * mag
        )
        bodies[j] := bj(
          vx = bj.vx + dx * bi.mass * mag,
          vy = bj.vy + dy * bi.mass * mag,
          vz = bj.vz + dz * bi.mass * mag
        )
    for(0, n - 1) fn(k)
      val b = bodies[k]
      bodies[k] := b(
        x = b.x + dt * b.vx,
        y = b.y + dt * b.vy,
        z = b.z + dt * b.vz
      )
  bodies

pub fun main() : <console,exn,ndet,div> ()
  val steps = match get-args()
    Cons(arg, _) -> arg.parse-int.default(default-steps)
    Nil -> default-steps
  val b0 = offset-momentum(initial-bodies())
  val e0 = energy(b0)
  val b1 = run-steps(b0, dt-default, steps)
  val e1 = energy(b1)
  println(e0.show-fixed(9))
  println(e1.show-fixed(9))
