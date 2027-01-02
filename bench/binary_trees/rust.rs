use std::hint::black_box;

const MIN_DEPTH: i64 = 4;
const MAX_DEPTH: i64 = 18;

enum Tree {
    Leaf,
    Node(Box<Tree>, Box<Tree>),
}

fn make_tree(depth: i64) -> Tree {
    if depth <= 0 {
        Tree::Leaf
    } else {
        Tree::Node(
            Box::new(make_tree(depth - 1)),
            Box::new(make_tree(depth - 1)),
        )
    }
}

fn check_tree(t: &Tree) -> i64 {
    match t {
        Tree::Leaf => 1,
        Tree::Node(left, right) => 1 + check_tree(left) + check_tree(right),
    }
}

fn main() {
    let max_depth = black_box(MAX_DEPTH);
    let stretch_depth = max_depth + 1;
    let stretch_check = check_tree(&make_tree(stretch_depth));
    println!("stretch tree of depth {stretch_depth}\t check: {stretch_check}");

    let long_lived_tree = make_tree(max_depth);
    let mut depth = MIN_DEPTH;
    while depth <= max_depth {
        let iterations = 1i64 << (max_depth - depth + MIN_DEPTH);
        let mut total = 0i64;
        for _ in 0..iterations {
            total += check_tree(&make_tree(depth));
        }
        println!("{iterations}\t trees of depth {depth}\t check: {total}");
        depth += 2;
    }

    let long_check = check_tree(&long_lived_tree);
    println!("long lived tree of depth {max_depth}\t check: {long_check}");
}
