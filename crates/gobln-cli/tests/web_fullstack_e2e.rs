use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_project(tag: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_web_fullstack_e2e_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/client")).expect("mkdir client");
    fs::create_dir_all(dir.join("src/server")).expect("mkdir server");
    dir
}

#[test]
fn gob_build_web_fullstack_emits_index_app_js_and_client_wasm() {
    let proj = temp_project("build_ok");
    fs::write(
        proj.join("gob.toml"),
        r#"
[package]
name = "counter"
version = "0.1.0"
kind = "web-fullstack"

[web]
bind = "127.0.0.1:8080"
client_entry = "src/client/app.gob"
server_dir = "src/server"
dist_dir = "target/web"
"#,
    )
    .expect("write gob.toml");
    fs::write(
        proj.join("src/server/counter.gob"),
        r#"
fn _helper(x: i64) -> i64 {
  x
}

fn increment(n: i64) -> i64 {
  _helper(n + 1)
}
"#,
    )
    .expect("write counter.gob");
    fs::write(
        proj.join("src/client/app.gob"),
        r#"
use web::dom::{h1, text, render_html};

fn main() {
  let _html = render_html(h1([], [text("Counter")]));
}
"#,
    )
    .expect("write app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out = Command::new(gob)
        .args(["build"])
        .current_dir(&proj)
        .output()
        .expect("run gob build");
    assert!(
        out.status.success(),
        "gob build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("1 RPC endpoint(s)"), "{stdout}");

    let dist = proj.join("target/web");
    let index_html = fs::read_to_string(dist.join("index.html")).expect("read index.html");
    let app_js = fs::read_to_string(dist.join("app.js")).expect("read app.js");
    let wasm = fs::read(dist.join("client.wasm")).expect("read client.wasm");

    assert!(index_html.contains("<title>counter</title>"), "{index_html}");
    assert!(
        index_html.contains("<script type=\"module\" src=\"/app.js\"></script>"),
        "{index_html}"
    );
    assert!(app_js.contains("rpc_call"), "{app_js}");
    assert!(app_js.contains("gob_mount"), "{app_js}");
    assert!(wasm.starts_with(b"\0asm"), "invalid wasm header");

    let _ = fs::remove_dir_all(&proj);
}

#[test]
fn gob_build_web_fullstack_rejects_client_fs_and_server_closure_rpc() {
    // 1. Client using `Fs` must fail.
    let proj_fs = temp_project("client_fs");
    fs::write(
        proj_fs.join("gob.toml"),
        "[package]\nname = \"bad\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_fs.join("src/client/app.gob"),
        "fn main() with(Fs) { let _ = Fs::exists(\"x\"); }\n",
    )
    .expect("write app.gob");

    let gob = env!("CARGO_BIN_EXE_gob");
    let out_fs = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_fs)
        .output()
        .expect("run gob build");
    assert!(!out_fs.status.success(), "client Fs must fail");
    let err_fs = String::from_utf8_lossy(&out_fs.stderr);
    assert!(err_fs.contains("server-only effect `Fs`"), "{err_fs}");
    let _ = fs::remove_dir_all(&proj_fs);

    // 2. Server RPC taking closure must fail.
    let proj_cb = temp_project("server_cb");
    fs::write(
        proj_cb.join("gob.toml"),
        "[package]\nname = \"bad\"\nkind = \"web-fullstack\"\n",
    )
    .expect("write gob.toml");
    fs::write(
        proj_cb.join("src/server/api.gob"),
        "fn run(f: fn(i64) -> i64) -> i64 { f(1) }\n",
    )
    .expect("write api.gob");
    fs::write(proj_cb.join("src/client/app.gob"), "fn main() {}\n").expect("write app.gob");

    let out_cb = Command::new(gob)
        .args(["build"])
        .current_dir(&proj_cb)
        .output()
        .expect("run gob build");
    assert!(!out_cb.status.success(), "closure RPC must fail");
    let err_cb = String::from_utf8_lossy(&out_cb.stderr);
    assert!(err_cb.contains("not MessagePack-serializable"), "{err_cb}");
    let _ = fs::remove_dir_all(&proj_cb);
}
