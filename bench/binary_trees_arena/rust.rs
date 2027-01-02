use std::hint::black_box;
use std::process::ExitCode;

const MIN_DEPTH: i64 = 4;
const MAX_DEPTH: i64 = 18;

// ===== Mode 1: Generational Vec arena (mirrors Arena[T] + Id[T] semantics) =====

#[derive(Clone, Copy)]
struct GenId {
    index: usize,
    generation: u32,
}

#[derive(Clone, Copy)]
enum GenNode {
    Leaf,
    Branch(GenId, GenId),
}

struct GenSlot {
    generation: u32,
    node: GenNode,
}

struct GenArena {
    slots: Vec<GenSlot>,
}

impl GenArena {
    fn new() -> Self {
        Self { slots: Vec::new() }
    }

    fn alloc(&mut self, node: GenNode) -> GenId {
        let index = self.slots.len();
        let generation = 0u32;
        self.slots.push(GenSlot { generation, node });
        GenId { index, generation }
    }

    fn get(&self, id: GenId) -> Option<GenNode> {
        let slot = self.slots.get(id.index)?;
        if slot.generation == id.generation {
            Some(slot.node)
        } else {
            None
        }
    }
}

fn gen_make_tree(arena: &mut GenArena, depth: i64) -> GenId {
    if depth <= 0 {
        arena.alloc(GenNode::Leaf)
    } else {
        let left = gen_make_tree(arena, depth - 1);
        let right = gen_make_tree(arena, depth - 1);
        arena.alloc(GenNode::Branch(left, right))
    }
}

fn gen_check_tree(arena: &GenArena, id: GenId) -> i64 {
    match arena.get(id).expect("live generational handle") {
        GenNode::Leaf => 1,
        GenNode::Branch(left, right) => {
            1 + gen_check_tree(arena, left) + gen_check_tree(arena, right)
        }
    }
}

fn run_gen() {
    let max_depth = black_box(MAX_DEPTH);
    let stretch_depth = max_depth + 1;
    let stretch_check = {
        let mut arena = GenArena::new();
        let root = gen_make_tree(&mut arena, stretch_depth);
        gen_check_tree(&arena, root)
    };
    println!("stretch tree of depth {stretch_depth}\t check: {stretch_check}");

    let mut long_arena = GenArena::new();
    let long_root = gen_make_tree(&mut long_arena, max_depth);

    let mut depth = MIN_DEPTH;
    while depth <= max_depth {
        let iterations = 1i64 << (max_depth - depth + MIN_DEPTH);
        let mut total = 0i64;
        for _ in 0..iterations {
            let mut arena = GenArena::new();
            let root = gen_make_tree(&mut arena, depth);
            total += gen_check_tree(&arena, root);
        }
        println!("{iterations}\t trees of depth {depth}\t check: {total}");
        depth += 2;
    }

    let long_check = gen_check_tree(&long_arena, long_root);
    println!("long lived tree of depth {max_depth}\t check: {long_check}");
}

// ===== Mode 2: Plain non-generational Vec<Node> + index reference =====

#[derive(Clone, Copy)]
enum PlainNode {
    Leaf,
    Branch(usize, usize),
}

struct PlainArena {
    nodes: Vec<PlainNode>,
}

impl PlainArena {
    fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    fn alloc(&mut self, node: PlainNode) -> usize {
        let index = self.nodes.len();
        self.nodes.push(node);
        index
    }

    fn get(&self, index: usize) -> PlainNode {
        self.nodes[index]
    }
}

fn plain_make_tree(arena: &mut PlainArena, depth: i64) -> usize {
    if depth <= 0 {
        arena.alloc(PlainNode::Leaf)
    } else {
        let left = plain_make_tree(arena, depth - 1);
        let right = plain_make_tree(arena, depth - 1);
        arena.alloc(PlainNode::Branch(left, right))
    }
}

fn plain_check_tree(arena: &PlainArena, index: usize) -> i64 {
    match arena.get(index) {
        PlainNode::Leaf => 1,
        PlainNode::Branch(left, right) => {
            1 + plain_check_tree(arena, left) + plain_check_tree(arena, right)
        }
    }
}

fn run_plain() {
    let max_depth = black_box(MAX_DEPTH);
    let stretch_depth = max_depth + 1;
    let stretch_check = {
        let mut arena = PlainArena::new();
        let root = plain_make_tree(&mut arena, stretch_depth);
        plain_check_tree(&arena, root)
    };
    println!("stretch tree of depth {stretch_depth}\t check: {stretch_check}");

    let mut long_arena = PlainArena::new();
    let long_root = plain_make_tree(&mut long_arena, max_depth);

    let mut depth = MIN_DEPTH;
    while depth <= max_depth {
        let iterations = 1i64 << (max_depth - depth + MIN_DEPTH);
        let mut total = 0i64;
        for _ in 0..iterations {
            let mut arena = PlainArena::new();
            let root = plain_make_tree(&mut arena, depth);
            total += plain_check_tree(&arena, root);
        }
        println!("{iterations}\t trees of depth {depth}\t check: {total}");
        depth += 2;
    }

    let long_check = plain_check_tree(&long_arena, long_root);
    println!("long lived tree of depth {max_depth}\t check: {long_check}");
}

fn main() -> ExitCode {
    let mut mode = "gen".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => match args.next() {
                Some(v) => mode = v,
                None => {
                    eprintln!("error: --mode requires a value (gen or plain)");
                    return ExitCode::from(2);
                }
            },
            other => {
                eprintln!("error: unknown argument `{other}` (expected --mode gen|plain)");
                return ExitCode::from(2);
            }
        }
    }

    match mode.as_str() {
        "gen" => {
            run_gen();
            ExitCode::SUCCESS
        }
        "plain" => {
            run_plain();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("error: invalid --mode `{other}` (expected gen or plain)");
            ExitCode::from(2)
        }
    }
}
