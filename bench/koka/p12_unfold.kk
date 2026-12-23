import std/num/int64

val repeat-count : int64 = 10.int64
val target : int64 = 500.int64

fun count-divisors-loop( n : int64, d : int64, cnt : int64 ) : div int64
  if d * d > n then
    cnt
  elif n % d == 0.int64 then
    if d * d == n then
      count-divisors-loop(n, d + 1.int64, cnt + 1.int64)
    else
      count-divisors-loop(n, d + 1.int64, cnt + 2.int64)
  else
    count-divisors-loop(n, d + 1.int64, cnt)

fun count-divisors( n : int64 ) : div int64
  count-divisors-loop(n, 1.int64, 0.int64)

fun unfold-find( state : s, step : s -> maybe<(a, s)>, pred : a -> div bool ) : div maybe<a>
  match step(state)
    Nothing -> Nothing
    Just((x, next)) ->
      if pred(x) then Just(x)
      else unfold-find(next, step, pred)

fun solve-once( tgt : int64 ) : div int64
  val step = fn((acc, k) : (int64, int64))
    val next = acc + k
    Just((next, (next, k + 1.int64)))
  match unfold-find((0.int64, 1.int64), step, fn(t) count-divisors(t) > tgt)
    Just(ans) -> ans
    Nothing   -> 0.int64

pub fun main() : <console,div> ()
  var last := 0.int64
  var total := 0.int64
  var i := 0.int64
  while { i < repeat-count }
    val ans = solve-once(target)
    last := ans
    total := total + ans
    i := i + 1.int64
  println(last.show ++ " " ++ total.show)
