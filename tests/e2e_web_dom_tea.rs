//! End-to-end tests for Phase 1 `library/web/{dom,tea}.gob` across Native LLVM and WASI.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("GOB_BIN") {
        return PathBuf::from(p);
    }
    workspace_root().join("target/release/gob")
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_web_dom_tea_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn e2e_web_dom_and_tea_native_wasi_parity() {
    let dir = fresh_temp_dir("parity");
    let src_path = dir.join("app.gob");
    let src = r#"
use web::dom::{
  main,
  div,
  section,
  header,
  footer,
  h1,
  h2,
  h3,
  p,
  span,
  ul,
  li,
  button,
  a,
  text,
  empty,
  attr,
  class,
  id,
  disabled,
  render_html,
};
use web::tea::{cell, get, set, is_dirty, clear_dirty, map};

fn counter_view(count: i64, is_locked: bool) -> String {
  let tree = main(
    [id("app"), class("counter")],
    [
      header([], [h1([], [text("Counter")])]),
      section(
        [],
        [
          p([class("value")], [text("count={count}")]),
          p([class("xss"), attr("data-raw", "<script>&\"'")], [text("<script>&\"'")]),
          button([disabled(is_locked)], [text("+1")]),
          button([disabled(false)], [text("-1")]),
          empty(),
        ],
      ),
      div([], [h2([], [text("List")]), h3([], [text("Sub")]), ul([], [li([], [span([], [a([attr("href", "/?a=1&b=2")], [text("link")])])])])]),
      footer([], [text("done")]),
    ],
  );
  render_html(tree)
}

fn main() with(Console) {
  let c0 = cell(41);
  assert_eq(get(c0), 41);
  assert_eq(is_dirty(c0), false);
  let c1 = set(c0, 42);
  assert_eq(get(c1), 42);
  assert_eq(is_dirty(c1), true);
  assert_eq(map[i64, i64](c1, |x: i64| x * 2), 84);
  let c2 = clear_dirty(c1);
  assert_eq(get(c2), 42);
  assert_eq(is_dirty(c2), false);

  let html = counter_view(get(c2), true);
  Console::println(html);
}
"#;
    fs::write(&src_path, src).expect("write app.gob");

    let gob = gob_bin();
    let expected = concat!(
        "<main id=\"app\" class=\"counter\">",
        "<header><h1>Counter</h1></header>",
        "<section>",
        "<p class=\"value\">count=42</p>",
        "<p class=\"xss\" data-raw=\"&lt;script&gt;&amp;&quot;&#39;\">&lt;script&gt;&amp;&quot;&#39;</p>",
        "<button disabled>+1</button>",
        "<button>-1</button>",
        "</section>",
        "<div><h2>List</h2><h3>Sub</h3><ul><li><span><a href=\"/?a=1&amp;b=2\">link</a></span></li></ul></div>",
        "<footer>done</footer>",
        "</main>\n",
    );

    let native_out = Command::new(&gob)
        .args(["exec", "--target", "llvm", src_path.to_str().unwrap()])
        .output()
        .expect("run gob exec --target llvm");
    assert!(
        native_out.status.success(),
        "native execution failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&native_out.stdout),
        String::from_utf8_lossy(&native_out.stderr)
    );
    let native_stdout = String::from_utf8(native_out.stdout).expect("native stdout utf-8");
    assert_eq!(native_stdout, expected, "native HTML mismatch");

    let wasi_out = Command::new(&gob)
        .args(["exec", "--target", "wasi", src_path.to_str().unwrap()])
        .output()
        .expect("run gob exec --target wasi");
    assert!(
        wasi_out.status.success(),
        "wasi execution failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&wasi_out.stdout),
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    let wasi_stdout = String::from_utf8(wasi_out.stdout).expect("wasi stdout utf-8");
    assert_eq!(wasi_stdout, expected, "wasi HTML mismatch");
    assert_eq!(native_stdout, wasi_stdout, "native/wasi byte parity mismatch");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_web_dom_disabled_false_omits_attr_and_empty_renders_blank() {
    let dir = fresh_temp_dir("disabled_empty");
    let src_path = dir.join("app.gob");
    let src = r#"
use web::dom::{button, disabled, empty, text, render_html};

fn main() with(Console) {
  Console::println("[{render_html(empty())}]");
  Console::println(render_html(button([disabled(false)], [text("ok")])));
  Console::println(render_html(button([disabled(true)], [text("no")])));
}
"#;
    fs::write(&src_path, src).expect("write app.gob");

    let gob = gob_bin();
    for target in ["llvm", "wasi"] {
        let out = Command::new(&gob)
            .args(["exec", "--target", target, src_path.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("gob exec --target {target} failed: {e}"));
        assert!(
            out.status.success(),
            "target {target} failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "[]\n<button>ok</button>\n<button disabled>no</button>\n",
            "unexpected output for target {target}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_web_dom_anchor_and_keyed_list_native_wasi_parity() {
    let dir = fresh_temp_dir("slots");
    let src_path = dir.join("slots.gob");
    let src = r#"
use web::dom::{div, ul, li, p, class, text, when, switch_branch, each_keyed, render_html};

type Todo = (id: String, title: String);

fn render_slots(todos: Vec[Todo]) -> String {
  let view = div(
    [],
    [
      when("loading", true, || p([class("loading")], [text("Updating...")])),
      when("loading", false, || {
        assert(false);
        p([], [text("unreachable")])
      }),
      switch_branch("err", "some", || p([class("error")], [text("boom")])),
      ul(
        [],
        [
          each_keyed(
            "todos",
            todos,
            |t: Todo| t.id,
            |t: Todo| li([], [text(t.title)]),
          ),
        ],
      ),
    ],
  );
  render_html(view)
}

fn main() with(Console) {
  let todos: Vec[Todo] = [
    Todo(id: "t-1", title: "Buy milk & eggs"),
    Todo(id: "t-->2", title: "<script>alert(1)</script>"),
  ];
  Console::println(render_slots(todos));
}
"#;
    fs::write(&src_path, src).expect("write slots.gob");

    let expected = concat!(
        "<div>",
        "<!--when:loading:true--><p class=\"loading\">Updating...</p><!--/when:loading-->",
        "<!--when:loading:false--><!--/when:loading-->",
        "<!--when:err:some--><p class=\"error\">boom</p><!--/when:err-->",
        "<ul>",
        "<!--each:todos-->",
        "<!--key:t-1--><li>Buy milk &amp; eggs</li><!--/key:t-1-->",
        "<!--key:t--&gt;2--><li>&lt;script&gt;alert(1)&lt;/script&gt;</li><!--/key:t--&gt;2-->",
        "<!--/each:todos-->",
        "</ul>",
        "</div>\n",
    );

    let gob = gob_bin();
    let native_out = Command::new(&gob)
        .args(["exec", "--target", "llvm", src_path.to_str().unwrap()])
        .output()
        .expect("run slots native");
    assert!(
        native_out.status.success(),
        "native failed:\nstderr={}",
        String::from_utf8_lossy(&native_out.stderr)
    );
    let native_stdout = String::from_utf8(native_out.stdout).expect("native utf-8");
    assert_eq!(native_stdout, expected, "native slot HTML mismatch");

    let wasi_out = Command::new(&gob)
        .args(["exec", "--target", "wasi", src_path.to_str().unwrap()])
        .output()
        .expect("run slots wasi");
    assert!(
        wasi_out.status.success(),
        "wasi failed:\nstderr={}",
        String::from_utf8_lossy(&wasi_out.stderr)
    );
    let wasi_stdout = String::from_utf8(wasi_out.stdout).expect("wasi utf-8");
    assert_eq!(wasi_stdout, expected, "wasi slot HTML mismatch");
    assert_eq!(native_stdout, wasi_stdout, "native/wasi byte parity mismatch");

    let _ = fs::remove_dir_all(&dir);
}
