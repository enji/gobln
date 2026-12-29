//! Zero-dependency HTML and ES-module JS bootstrap assets for Gobln `web-fullstack` apps.

use std::fs;
use std::io;
use std::path::Path;

/// Minimal ES-module bootstrap script loading `/client.wasm` and bridging DOM/RPC hooks.
pub const APP_JS: &str = r#"const encoder = new TextEncoder();
const decoder = new TextDecoder();

function readUtf8(memory, ptr, len) {
  return decoder.decode(new Uint8Array(memory.buffer, ptr, len));
}

function decodeMsgpack(bytes) {
  const buf = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  let pos = 0;

  function need(n) {
    if (pos + n > buf.length) {
      throw new Error("Unexpected EOF in MessagePack payload");
    }
  }

  function readStr(len) {
    need(len);
    const out = decoder.decode(buf.subarray(pos, pos + len));
    pos += len;
    return out;
  }

  function readBin(len) {
    need(len);
    const out = buf.slice(pos, pos + len);
    pos += len;
    return out;
  }

  function readArray(len) {
    const out = new Array(len);
    for (let i = 0; i < len; i += 1) {
      out[i] = readValue();
    }
    return out;
  }

  function readValue() {
    need(1);
    const tag = buf[pos];
    pos += 1;
    if (tag <= 0x7f) {
      return tag;
    }
    if (tag >= 0xe0) {
      return tag - 256;
    }
    if (tag >= 0x90 && tag <= 0x9f) {
      return readArray(tag & 0x0f);
    }
    if (tag >= 0xa0 && tag <= 0xbf) {
      return readStr(tag & 0x1f);
    }
    switch (tag) {
      case 0xc0:
        return null;
      case 0xc2:
        return false;
      case 0xc3:
        return true;
      case 0xc4: {
        need(1);
        const len = buf[pos];
        pos += 1;
        return readBin(len);
      }
      case 0xc5: {
        need(2);
        const len = dv.getUint16(pos, false);
        pos += 2;
        return readBin(len);
      }
      case 0xcc: {
        need(1);
        const v = buf[pos];
        pos += 1;
        return v;
      }
      case 0xcd: {
        need(2);
        const v = dv.getUint16(pos, false);
        pos += 2;
        return v;
      }
      case 0xce: {
        need(4);
        const v = dv.getUint32(pos, false);
        pos += 4;
        return v;
      }
      case 0xd0: {
        need(1);
        const v = dv.getInt8(pos);
        pos += 1;
        return v;
      }
      case 0xd1: {
        need(2);
        const v = dv.getInt16(pos, false);
        pos += 2;
        return v;
      }
      case 0xd2: {
        need(4);
        const v = dv.getInt32(pos, false);
        pos += 4;
        return v;
      }
      case 0xd9: {
        need(1);
        const len = buf[pos];
        pos += 1;
        return readStr(len);
      }
      case 0xda: {
        need(2);
        const len = dv.getUint16(pos, false);
        pos += 2;
        return readStr(len);
      }
      case 0xdc: {
        need(2);
        const len = dv.getUint16(pos, false);
        pos += 2;
        return readArray(len);
      }
      default:
        throw new Error(`Unsupported MessagePack tag: 0x${tag.toString(16)}`);
    }
  }

  const value = readValue();
  if (pos !== buf.length) {
    throw new Error("Trailing bytes in MessagePack payload");
  }
  return value;
}

function indexAnchors(root, anchors, lists) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_COMMENT);
  let node = walker.nextNode();
  while (node !== null) {
    const data = node.data || "";
    if (data.startsWith("when:")) {
      const rest = data.slice(5);
      const sep = rest.lastIndexOf(":");
      if (sep !== -1) {
        const slot = rest.slice(0, sep);
        const branch = rest.slice(sep + 1);
        const entry = anchors.get(slot) || { start: null, end: null, branch: null };
        entry.start = node;
        entry.branch = branch;
        anchors.set(slot, entry);
      }
    } else if (data.startsWith("/when:")) {
      const slot = data.slice(6);
      const entry = anchors.get(slot) || { start: null, end: null, branch: null };
      entry.end = node;
      anchors.set(slot, entry);
    } else if (data.startsWith("each:")) {
      const slot = data.slice(5);
      const entry = lists.get(slot) || { start: null, end: null };
      entry.start = node;
      lists.set(slot, entry);
    } else if (data.startsWith("/each:")) {
      const slot = data.slice(6);
      const entry = lists.get(slot) || { start: null, end: null };
      entry.end = node;
      lists.set(slot, entry);
    }
    node = walker.nextNode();
  }
}

async function boot() {
  const root = document.getElementById("app");
  if (!root) {
    throw new Error("Missing #app mount container");
  }

  const anchors = new Map();
  const lists = new Map();
  let exports = null;
  let stateBytes = null;

  function indexComments(target) {
    anchors.clear();
    lists.clear();
    indexAnchors(target, anchors, lists);
  }

  function mountHtml(html) {
    root.innerHTML = html;
    indexComments(root);
  }

  function setSlotText(slot, text) {
    const escaped = typeof CSS !== "undefined" && typeof CSS.escape === "function"
      ? CSS.escape(slot)
      : slot.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
    const el = root.querySelector(`[data-gob-slot="${escaped}"]`);
    if (el) {
      el.textContent = text;
    }
  }

  function replaceAnchor(slot, branch, html) {
    const entry = anchors.get(slot);
    if (!entry || !entry.start || !entry.end) {
      return;
    }
    if (entry.branch === branch) {
      return;
    }
    const range = document.createRange();
    range.setStartAfter(entry.start);
    range.setEndBefore(entry.end);
    range.deleteContents();
    const template = document.createElement("template");
    template.innerHTML = html;
    const frag = template.content;
    indexAnchors(frag, anchors, lists);
    entry.end.parentNode.insertBefore(frag, entry.end);
    entry.start.data = `when:${slot}:${branch}`;
    entry.branch = branch;
  }

  function sendRpc(reqId, path, body) {
    fetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/msgpack" },
      body,
    })
      .then(async (resp) => {
        const buf = new Uint8Array(await resp.arrayBuffer());
        const outPtr = buf.length > 0 ? exports.gob_alloc(buf.length, 1) : 0;
        const useState = exports.gob_on_rpc.length >= 6 && stateBytes !== null && stateBytes.length > 0;
        const stateLen = useState ? stateBytes.length : 0;
        let statePtr = 0;
        let packed;
        try {
          if (buf.length > 0) {
            new Uint8Array(exports.memory.buffer, outPtr, buf.length).set(buf);
          }
          if (stateLen > 0) {
            statePtr = exports.gob_alloc(stateLen, 1);
            new Uint8Array(exports.memory.buffer, statePtr, stateLen).set(stateBytes);
          }
          packed = exports.gob_on_rpc.length >= 6
            ? exports.gob_on_rpc(reqId, resp.status, statePtr, stateLen, outPtr, buf.length)
            : exports.gob_on_rpc(reqId, resp.status, outPtr, buf.length);
        } finally {
          if (statePtr !== 0) {
            exports.gob_free(statePtr, stateLen, 1);
          }
          if (outPtr !== 0) {
            exports.gob_free(outPtr, buf.length, 1);
          }
        }
        consumePackedResult(packed);
      })
      .catch((err) => {
        console.error(String(err));
        const packed = exports.gob_on_rpc.length >= 6
          ? exports.gob_on_rpc(reqId, 0, 0, 0, 0, 0)
          : exports.gob_on_rpc(reqId, 0, 0, 0);
        consumePackedResult(packed);
      });
  }

  function logError(message) {
    console.error(message);
  }

  function dispatchCmd(cmd) {
    if (!Array.isArray(cmd) || cmd.length === 0) {
      logError(`Invalid TEA command: ${String(cmd)}`);
      return;
    }
    switch (cmd[0]) {
      case 0:
        mountHtml(cmd[1]);
        break;
      case 1:
        setSlotText(cmd[1], cmd[2]);
        break;
      case 2:
        replaceAnchor(cmd[1], cmd[2], cmd[3]);
        break;
      case 3: {
        const body = cmd[3] instanceof Uint8Array ? cmd[3] : new Uint8Array(cmd[3]);
        sendRpc(cmd[1], cmd[2], body);
        break;
      }
      case 4:
        logError(cmd[1]);
        break;
      default:
        logError(`Unknown TEA command tag: ${String(cmd[0])}`);
        break;
    }
  }

  function applyResult(nextState, cmds) {
    if (nextState !== null && nextState !== undefined) {
      stateBytes = nextState instanceof Uint8Array ? nextState : new Uint8Array(nextState);
    }
    if (Array.isArray(cmds)) {
      for (const cmd of cmds) {
        dispatchCmd(cmd);
      }
    }
  }

  function runTeaResult(result) {
    if (Array.isArray(result) && result.length >= 2) {
      applyResult(result[0], result[1]);
    }
  }

  function consumePackedResult(packed) {
    if (typeof packed !== "bigint") {
      return;
    }
    const ptr = Number((packed >> 32n) & 0xffffffffn);
    const len = Number(packed & 0xffffffffn);
    if (len === 0) {
      return;
    }
    const view = new Uint8Array(exports.memory.buffer, ptr, len);
    const copy = view.slice();
    exports.gob_free(ptr, len, 1);
    const decoded = decodeMsgpack(copy);
    runTeaResult(decoded);
  }

  const imports = {
    env: {
      dom_mount(ptr, len) {
        mountHtml(readUtf8(exports.memory, ptr, len));
      },

      dom_set_text(slotPtr, slotLen, textPtr, textLen) {
        const slot = readUtf8(exports.memory, slotPtr, slotLen);
        const text = readUtf8(exports.memory, textPtr, textLen);
        setSlotText(slot, text);
      },

      rpc_call(reqId, pathPtr, pathLen, bodyPtr, bodyLen) {
        const path = readUtf8(exports.memory, pathPtr, pathLen);
        const body = new Uint8Array(exports.memory.buffer, bodyPtr, bodyLen).slice();
        sendRpc(reqId, path, body);
      },

      dom_replace_anchor(slotPtr, slotLen, branchPtr, branchLen, htmlPtr, htmlLen) {
        const slot = readUtf8(exports.memory, slotPtr, slotLen);
        const branch = readUtf8(exports.memory, branchPtr, branchLen);
        const html = readUtf8(exports.memory, htmlPtr, htmlLen);
        replaceAnchor(slot, branch, html);
      },

      console_error(ptr, len) {
        logError(readUtf8(exports.memory, ptr, len));
      },
    },
  };

  const { instance } = await WebAssembly.instantiateStreaming(fetch("/client.wasm"), imports);
  exports = instance.exports;

  consumePackedResult(exports.gob_mount());
  indexComments(root);

  function dispatchEvent(msg) {
    const bytes = encoder.encode(msg);
    const ptr = bytes.length > 0 ? exports.gob_alloc(bytes.length, 1) : 0;
    const useState = exports.gob_dispatch.length >= 4 && stateBytes !== null && stateBytes.length > 0;
    const stateLen = useState ? stateBytes.length : 0;
    let statePtr = 0;
    let packed;
    try {
      if (bytes.length > 0) {
        new Uint8Array(exports.memory.buffer, ptr, bytes.length).set(bytes);
      }
      if (stateLen > 0) {
        statePtr = exports.gob_alloc(stateLen, 1);
        new Uint8Array(exports.memory.buffer, statePtr, stateLen).set(stateBytes);
      }
      packed = exports.gob_dispatch.length >= 4
        ? exports.gob_dispatch(statePtr, stateLen, ptr, bytes.length)
        : exports.gob_dispatch(ptr, bytes.length);
    } finally {
      if (statePtr !== 0) {
        exports.gob_free(statePtr, stateLen, 1);
      }
      if (ptr !== 0) {
        exports.gob_free(ptr, bytes.length, 1);
      }
    }
    consumePackedResult(packed);
  }

  root.addEventListener("click", (event) => {
    const target = event.target instanceof Element ? event.target.closest("[data-gob-click]") : null;
    if (!target || !root.contains(target)) {
      return;
    }
    const msg = target.getAttribute("data-gob-click") || "";
    dispatchEvent(msg);
  });

  root.addEventListener("input", (e) => {
    const el = e.target instanceof Element ? e.target.closest("[data-gob-input]") : null;
    if (!el || !root.contains(el)) {
      return;
    }
    const prefix = el.getAttribute("data-gob-input") || "";
    if (!prefix) {
      return;
    }
    const value = "value" in el ? String(el.value) : "";
    dispatchEvent(`${prefix}:${value}`);
  });

  root.addEventListener("keydown", (e) => {
    const el = e.target instanceof Element ? e.target.closest("[data-gob-keydown]") : null;
    if (!el || !root.contains(el)) {
      return;
    }
    if (e.isComposing) {
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      const action = el.getAttribute("data-gob-keydown") || "";
      if (!action) {
        return;
      }
      dispatchEvent(action);
    }
  });
}

boot().catch((err) => console.error(err));
"#;

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders the minimal `index.html` bootstrap document with an HTML-escaped `<title>`.
pub fn render_index_html(title: &str) -> String {
    let escaped_title = escape_html(title);
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n  <title>{escaped_title}</title>\n</head>\n<body>\n  <div id=\"app\"></div>\n  <script type=\"module\" src=\"/app.js\"></script>\n</body>\n</html>\n"
    )
}

/// Deterministically writes `index.html` and `app.js` into `dist_dir` (creating it if needed).
pub fn write_bootstrap_assets(dist_dir: &Path, title: &str) -> io::Result<()> {
    fs::create_dir_all(dist_dir)?;
    fs::write(dist_dir.join("index.html"), render_index_html(title))?;
    fs::write(dist_dir.join("app.js"), APP_JS)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dist(tag: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_rt_web_bootstrap_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn renders_index_html_and_escapes_title() {
        let html = render_index_html("Gobln Counter");
        assert!(html.contains("<title>Gobln Counter</title>"), "{html}");
        assert!(html.contains("<div id=\"app\"></div>"), "{html}");
        assert!(
            html.contains("<script type=\"module\" src=\"/app.js\"></script>"),
            "{html}"
        );

        let escaped = render_index_html("<script>&\"'");
        assert!(
            escaped.contains("<title>&lt;script&gt;&amp;&quot;&#39;</title>"),
            "{escaped}"
        );
    }

    #[test]
    fn app_js_contains_required_abi_hooks() {
        for hook in [
            "decodeMsgpack",
            "consumePackedResult",
            ">> 32n",
            "0xffffffffn",
            "runTeaResult(decoded)",
            "stateBytes",
            "applyResult",
            "dispatchCmd",
            "runTeaResult",
            "dom_mount",
            "dom_set_text",
            "data-gob-slot",
            "textContent",
            "indexComments",
            "rpc_call",
            "dom_replace_anchor",
            "console_error",
            "gob_mount",
            "gob_dispatch",
            "gob_on_rpc",
            "gob_alloc(buf.length, 1)",
            "gob_free(outPtr, buf.length, 1)",
            "gob_alloc(bytes.length, 1)",
            "gob_free(ptr, bytes.length, 1)",
            "application/msgpack",
            "data-gob-click",
            "SHOW_COMMENT",
            "instantiateStreaming",
        ] {
            assert!(APP_JS.contains(hook), "APP_JS missing hook `{hook}`");
        }
    }

    #[test]
    fn app_js_contains_input_and_keydown_delegation() {
        for hook in [
            "data-gob-click",
            "data-gob-input",
            "addEventListener(\"input\"",
            "data-gob-keydown",
            "addEventListener(\"keydown\"",
            "e.isComposing",
            "e.key === \"Enter\"",
        ] {
            assert!(APP_JS.contains(hook), "APP_JS missing hook `{hook}`");
        }
    }

    #[test]
    fn write_bootstrap_assets_is_deterministic() {
        let dir = temp_dist("det");
        write_bootstrap_assets(&dir, "Demo").expect("first write");
        let idx1 = fs::read(dir.join("index.html")).expect("read index 1");
        let js1 = fs::read(dir.join("app.js")).expect("read js 1");

        write_bootstrap_assets(&dir, "Demo").expect("second write");
        let idx2 = fs::read(dir.join("index.html")).expect("read index 2");
        let js2 = fs::read(dir.join("app.js")).expect("read js 2");

        assert_eq!(idx1, idx2);
        assert_eq!(js1, js2);
        assert_eq!(js1, APP_JS.as_bytes());
        assert_eq!(idx1, render_index_html("Demo").as_bytes());

        let _ = fs::remove_dir_all(&dir);
    }
}
