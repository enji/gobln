import std/num/int64

val min-depth : int64 = 4.int64
val default-max-depth : int64 = 18.int64

type tree
  Leaf
  Node(left : tree, right : tree)

fun make-tree(depth : int64) : div tree
  if depth <= 0.int64 then Leaf
  else Node(make-tree(depth - 1.int64), make-tree(depth - 1.int64))

fun check-tree(t : tree) : int64
  match t
    Leaf -> 1.int64
    Node(left, right) -> 1.int64 + check-tree(left) + check-tree(right)

fun sum-trees(iterations : int64, depth : int64, acc : int64) : div int64
  if iterations <= 0.int64 then acc
  else sum-trees(iterations - 1.int64, depth, acc + check-tree(make-tree(depth)))

fun loop-depths(depth : int64, max-depth : int64) : <console,div> ()
  if depth <= max-depth then
    val iterations = shl(1.int64, (max-depth - depth + min-depth).int)
    val total = sum-trees(iterations, depth, 0.int64)
    println(iterations.show ++ "\t trees of depth " ++ depth.show ++ "\t check: " ++ total.show)
    loop-depths(depth + 2.int64, max-depth)

pub fun main() : <console,div> ()
  val max-depth = default-max-depth
  val stretch-depth = max-depth + 1.int64
  val stretch-check = check-tree(make-tree(stretch-depth))
  println("stretch tree of depth " ++ stretch-depth.show ++ "\t check: " ++ stretch-check.show)

  val long-lived-tree = make-tree(max-depth)
  loop-depths(min-depth, max-depth)

  val long-check = check-tree(long-lived-tree)
  println("long lived tree of depth " ++ max-depth.show ++ "\t check: " ++ long-check.show)
