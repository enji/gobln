// Zero-dependency ES module shim for Gobln Core Wasm Reactor modules.
// Implements strictly the locked minimal `wasi_snapshot_preview1::{proc_exit, fd_write}` ABI.
// Blocking/CLI-only imports (fd_read, sleep_ms, fs_*, shell_run, async_yield) are intentionally omitted.

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

export class GoblnExitError extends Error {
  constructor(code) {
    super(`Guest exited with code ${code}`);
    this.name = "GoblnExitError";
    this.code = code;
  }
}

async function instantiateModule(source, imports) {
  if (source instanceof ArrayBuffer || ArrayBuffer.isView(source)) {
    return WebAssembly.instantiate(source, imports);
  }
  if (typeof WebAssembly.instantiateStreaming === "function") {
    try {
      const resp = source instanceof Response ? source : await fetch(source);
      return await WebAssembly.instantiateStreaming(resp, imports);
    } catch {
      const resp = source instanceof Response ? source : await fetch(source);
      const bytes = await resp.arrayBuffer();
      return WebAssembly.instantiate(bytes, imports);
    }
  }
  const resp = source instanceof Response ? source : await fetch(source);
  const bytes = await resp.arrayBuffer();
  return WebAssembly.instantiate(bytes, imports);
}

export async function loadGobln(urlOrBytes, handlers = {}) {
  const onPrint = handlers.onPrint ?? ((text) => console.log(text));
  const onError = handlers.onError ?? ((text) => console.error(text));

  let memoryRef = null;
  const viewBytes = () => new Uint8Array(memoryRef.buffer);
  const viewData = () => new DataView(memoryRef.buffer);

  const imports = {
    wasi_snapshot_preview1: {
      proc_exit(code) {
        throw new GoblnExitError(code);
      },
      fd_write(fd, iovs, iovsLen, nwritten) {
        const bytes = viewBytes();
        const dv = viewData();
        let total = 0;
        let out = "";
        for (let i = 0; i < iovsLen; i++) {
          const base = iovs + i * 8;
          const ptr = dv.getUint32(base, true);
          const len = dv.getUint32(base + 4, true);
          if (len > 0) {
            out += decoder.decode(bytes.subarray(ptr, ptr + len));
            total += len;
          }
        }
        dv.setUint32(nwritten, total, true);
        if (out.length > 0) {
          if (fd === 1) {
            onPrint(out);
          } else if (fd === 2) {
            onError(out);
          }
        }
        return 0;
      },
    },
  };

  const { instance, module } = await instantiateModule(urlOrBytes, imports);
  const ex = instance.exports;
  memoryRef = ex.memory;
  if (typeof ex.gob_init === "function") {
    ex.gob_init();
  }

  // Allocates a properly headered guest Perceus `String` (initial rc = 1).
  // Caller MUST release the returned handle with `gob_drop(handle)` in `finally`.
  function allocGuestString(str) {
    const encoded = encoder.encode(str);
    const len = encoded.byteLength;
    const tmpPtr = ex.gob_alloc(len, 1);
    try {
      if (len > 0) {
        // Re-read memory.buffer immediately after gob_alloc (may have grown).
        new Uint8Array(memoryRef.buffer).set(encoded, tmpPtr);
      }
      return ex.gob_string_new(tmpPtr, len);
    } finally {
      ex.gob_free(tmpPtr, len, 1);
    }
  }

  function readGuestString(handle) {
    const ptr = ex.gob_string_ptr(handle);
    const len = ex.gob_string_len(handle);
    if (len === 0) {
      return "";
    }
    // Re-read memory.buffer immediately before decoding.
    return decoder.decode(new Uint8Array(memoryRef.buffer).subarray(ptr, ptr + len));
  }

  function callString(fnName, input) {
    const arg = allocGuestString(input);
    try {
      const ret = ex[fnName](arg);
      try {
        return readGuestString(ret);
      } finally {
        ex.gob_drop(ret);
      }
    } finally {
      ex.gob_drop(arg);
    }
  }

  function callStringVoid(fnName, input) {
    const arg = allocGuestString(input);
    try {
      ex[fnName](arg);
    } finally {
      ex.gob_drop(arg);
    }
  }

  function liveAllocs() {
    return typeof ex.__gob_live_allocs === "function" ? ex.__gob_live_allocs() : null;
  }

  return {
    module,
    instance,
    exports: ex,
    memory: memoryRef,
    allocGuestString,
    readGuestString,
    callString,
    callStringVoid,
    liveAllocs,
  };
}
