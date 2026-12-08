import { describe, expect, test, vi } from 'vitest';
import {
  guardInstantiateNapiModule,
  wasmTrapGuardOf,
  type WasmTrap,
} from '../src/workerd-wasm-trap-guard';

// Exports `ok` (returns 42), `trap` (`unreachable`), `callOut` (calls the
// imported `env.callback`) and `table`, which holds the three at 0, 1 and 2.
const TEST_WASM = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x60, 0x00, 0x00, 0x60, 0x00,
  0x01, 0x7f, 0x02, 0x10, 0x01, 0x03, 0x65, 0x6e, 0x76, 0x08, 0x63, 0x61, 0x6c, 0x6c, 0x62, 0x61,
  0x63, 0x6b, 0x00, 0x00, 0x03, 0x04, 0x03, 0x01, 0x00, 0x00, 0x04, 0x04, 0x01, 0x70, 0x00, 0x03,
  0x07, 0x1f, 0x04, 0x02, 0x6f, 0x6b, 0x00, 0x01, 0x04, 0x74, 0x72, 0x61, 0x70, 0x00, 0x02, 0x07,
  0x63, 0x61, 0x6c, 0x6c, 0x4f, 0x75, 0x74, 0x00, 0x03, 0x05, 0x74, 0x61, 0x62, 0x6c, 0x65, 0x01,
  0x00, 0x09, 0x09, 0x01, 0x00, 0x41, 0x00, 0x0b, 0x03, 0x01, 0x02, 0x03, 0x0a, 0x0f, 0x03, 0x04,
  0x00, 0x41, 0x2a, 0x0b, 0x03, 0x00, 0x00, 0x0b, 0x04, 0x00, 0x10, 0x00, 0x0b,
]);

type Call = (...args: unknown[]) => unknown;

/**
 * Instantiate the test module through the guard, using the options the way
 * emnapi does, and return what the loader and emnapi would hold.
 */
async function guardedTestInstance(callback: () => void = () => {}) {
  const memory = new WebAssembly.Memory({ initial: 1 });
  const stderrWrites: number[] = [];
  const napiExports = {};
  let table!: WebAssembly.Table;
  let imports!: WebAssembly.Imports;
  let loaderView!: WebAssembly.Instance;
  const instantiate = guardInstantiateNapiModule(async (_wasmInput, options) => {
    imports = options.overwriteImports!({
      env: { callback, memory },
      wasi_snapshot_preview1: { fd_write: (fd: number) => stderrWrites.push(fd) },
    }) as WebAssembly.Imports;
    const { instance, module } = await WebAssembly.instantiate(TEST_WASM, imports);
    // emnapi reads the table export a wasm-ld module has.
    table = options.getTable!({ __indirect_function_table: instance.exports.table });
    options.beforeInit!({ instance, module });
    return { instance, module, napiModule: { exports: napiExports } };
  });
  const result = await instantiate(undefined, {
    beforeInit: ({ instance }) => {
      loaderView = instance;
    },
  });
  const guard = wasmTrapGuardOf(napiExports)!;
  const entry = (index: number) => table.get(index) as Call;
  return { guard, table, entry, imports, loaderView, result, memory, stderrWrites };
}

describe('workerd wasm trap guard', () => {
  test('passes calls through until a trap, then latches and stops every later call', async () => {
    let callbacks = 0;
    const { guard, table, entry, loaderView, result } = await guardedTestInstance(() => {
      callbacks += 1;
    });
    expect(table).toBeInstanceOf(WebAssembly.Table);
    expect(table.length).toBe(3);
    expect(entry(0)).toBe(entry(0));
    expect(entry(0)()).toBe(42);
    expect((loaderView.exports.ok as Call)()).toBe(42);
    expect((result.instance.exports.ok as Call)()).toBe(42);
    expect(entry(2)()).toBeUndefined();
    expect(callbacks).toBe(1);
    expect(guard.trap).toBeUndefined();

    const traps: WasmTrap[] = [];
    guard.onTrap((trap) => traps.push(trap));
    // The outermost guarded call takes the trap: its caller (an emnapi turn)
    // gets `undefined` instead of an error nobody would handle.
    expect(entry(1)()).toBeUndefined();
    expect(traps).toHaveLength(1);
    expect(guard.trap).toBe(traps[0]);
    expect(traps[0].error).toBeInstanceOf(WebAssembly.RuntimeError);
    expect(traps[0].failedAllocationBytes).toBeUndefined();
    expect(traps[0].memoryBytes).toBe(65_536);

    // No wasm runs again, through the table or the exports the loader holds.
    expect(entry(0)()).toBeUndefined();
    expect(entry(2)()).toBeUndefined();
    expect((loaderView.exports.ok as Call)()).toBeUndefined();
    expect(entry(1)()).toBeUndefined();
    expect(callbacks).toBe(1);
    expect(traps).toHaveLength(1);
    const late = vi.fn();
    guard.onTrap(late);
    expect(late).toHaveBeenCalledExactlyOnceWith(traps[0]);
  });

  test('rethrows a nested trap through the wasm frames above it to the outermost call', async () => {
    let inner: unknown;
    const { guard, entry } = await guardedTestInstance(() => {
      try {
        entry(1)();
      } catch (error) {
        inner = error;
        throw error;
      }
    });
    // callOut -> callback -> trap: the nested call rethrows into the callback,
    // whose throw unwinds callOut's frame; the outer call returns nothing.
    expect(entry(2)()).toBeUndefined();
    expect(inner).toBeInstanceOf(WebAssembly.RuntimeError);
    expect(guard.trap?.error).toBe(inner);
    expect(entry(0)()).toBeUndefined();
  });

  test('keeps the instance broken when code between two wasm frames swallows the trap', async () => {
    const { guard, entry } = await guardedTestInstance(() => {
      try {
        entry(1)();
      } catch {}
    });
    expect(entry(2)()).toBeUndefined();
    expect(guard.trap?.error).toBeInstanceOf(WebAssembly.RuntimeError);
    expect(entry(0)()).toBeUndefined();
  });

  test("reports the size from Rust's out-of-memory line on stderr", async () => {
    const { guard, entry, imports, memory, stderrWrites } = await guardedTestInstance();
    const fdWrite = imports.wasi_snapshot_preview1.fd_write as Call;
    const write = (fd: number, text: string) => {
      const bytes = new TextEncoder().encode(text);
      new Uint8Array(memory.buffer).set(bytes, 1024);
      const view = new DataView(memory.buffer);
      view.setUint32(64, 1024, true);
      view.setUint32(68, bytes.length, true);
      fdWrite(fd, 64, 1, 72);
    };
    write(2, 'memory allocation of 99 bytes failed\n');
    write(2, 'memory allocation of 1717787 bytes failed\n');
    write(1, 'memory allocation of 5 bytes failed\n');
    // Every write still reaches the runtime's own fd_write.
    expect(stderrWrites).toEqual([2, 2, 1]);
    expect(guard.trap).toBeUndefined();
    entry(1)();
    expect(guard.trap?.failedAllocationBytes).toBe(1_717_787);
  });

  test("rejects instantiation with a trap in the loader's registration", async () => {
    const instantiate = guardInstantiateNapiModule(async (_wasmInput, options) => {
      const { instance, module } = await WebAssembly.instantiate(TEST_WASM, {
        env: { callback: () => {} },
      });
      options.beforeInit!({ instance, module });
      return { instance, module, napiModule: { exports: {} } };
    });
    const registration = instantiate(undefined, {
      beforeInit: ({ instance }) => (instance.exports.trap as Call)(),
    });
    await expect(registration).rejects.toThrow(WebAssembly.RuntimeError);
  });

  test('leaves the rest of the table to the table itself', async () => {
    const { table, entry, result } = await guardedTestInstance();
    // The guard gives the instance's own table an own `get()`; the rest stays the table's.
    expect(result.instance.exports.table).toBe(table);
    const rawEntry: unknown = WebAssembly.Table.prototype.get.call(table, 0);
    table.grow(1);
    expect(table.length).toBe(4);
    table.set(3, rawEntry);
    expect(entry(3)()).toBe(42);
    expect(wasmTrapGuardOf({})).toBeUndefined();
  });
});
