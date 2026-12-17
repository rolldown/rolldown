// @ts-check

/** @import { DevRuntime } from './runtime-extra-dev-common.js' */

/** @type {typeof DevRuntime} */
// @ts-expect-error -- there's no way to declare a variable by JSDoc
var BaseDevRuntime = DevRuntime;

class ModuleHotContext {
  /**
   * @type {{ deps: [string], fn: (moduleExports: Record<string, any>[]) => void }[]}
   */
  acceptCallbacks = [];
  /**
   * @param {string} moduleId
   * @param {InstanceType<BaseDevRuntime>} devRuntime
   */
  constructor(moduleId, devRuntime) {
    this.moduleId = moduleId;
    this.devRuntime = devRuntime;
  }

  /**
   * @overload
   * @param {(mod: Record<string, any>) => void} cb
   * @returns {void}
   */
  /**
   * @param {...any} args
   * @returns {void}
   */
  accept(...args) {
    if (args.length === 1) {
      const [cb] = /** @type {[(mod: Record<string, any>) => void]} */ (args);
      const acceptingPath = this.moduleId;
      this.acceptCallbacks.push({
        deps: [acceptingPath],
        fn: cb,
      });
    } else if (args.length === 0) {}
    else {
      throw new Error('Invalid arguments for `import.meta.hot.accept`');
    }
  }

  invalidate() {
    socket.send(JSON.stringify({
      type: 'hmr:invalidate',
      moduleId: this.moduleId,
    }));
  }
}

/** @param {string} reason */
function reload(reason) {
  console.log(`[hmr]: Full reload required (${reason}), reloading page`);
  if (typeof location !== 'undefined') {
    location.reload();
  } else {
    console.log('[hmr]: location is undefined, cannot reload page');
  }
}

const RELOAD_GUARD_KEY = '__rolldown_hmr_reload__';
const RELOAD_GUARD_MS = 5000;

/**
 * Reloads, unless the page already reloaded for the same reason in the last few seconds. Such a
 * page would only get the same answer again, for example while the full build after an engine
 * full reload keeps failing, and it would reload forever.
 * @param {string} reason
 */
function reloadUnlessRepeated(reason) {
  const now = Date.now();
  /** @type {{ reason: string, time: number } | null} */
  let last = null;
  try {
    last = JSON.parse(sessionStorage.getItem(RELOAD_GUARD_KEY) ?? 'null');
  } catch {}
  if (last?.reason === reason && now - last.time < RELOAD_GUARD_MS) {
    console.warn(
      `[hmr]: Full reload required (${reason}), but the page just reloaded for it. Waiting for the next update.`,
    );
    return;
  }
  try {
    sessionStorage.setItem(RELOAD_GUARD_KEY, JSON.stringify({ reason, time: now }));
  } catch {}
  reload(reason);
}

// The client that `dev()` uses when no `implement` is given. It has no boundary walk, so every
// push reloads the page. It cannot learn the generation of the output it loaded, so its requests
// leave out `g`, and the engine fills in the generation of its last output.
// Limits:
// - It does not handle a closed socket, a reconnect, or a page restored from the back/forward
//   cache, and it ignores the changes a catch-up brings (`notifyCaughtUp` does nothing here). So
//   a page that missed pushes while the same engine kept updating can run old code without a
//   reload. A page of a restarted engine still reloads: its epoch does not match.
// - A reload gets new code only when the server rebuilds a stale output before it serves the
//   page (`ensureLatestBuildOutput`).
// - After it skips a repeated reload, the page waits for the next push. A page whose socket is
//   closed then keeps its old code until the user reloads it.
// Hosts that need more use their own client, as Vite does.
class DefaultDevRuntime extends BaseDevRuntime {
  knownGen = -1;
  /**
   * @type {Map<string, ModuleHotContext>}
   */
  moduleHotContexts = new Map();
  /**
   * @override
   * @param {string} moduleId
   */
  createModuleHotContext(moduleId) {
    const hotContext = new ModuleHotContext(moduleId, this);
    this.moduleHotContexts.set(moduleId, hotContext);
    return hotContext;
  }

  /**
   * @override
   * @param {string} reason
   */
  reloadNeeded(reason) {
    const first = this.reloadReason === undefined;
    super.reloadNeeded(reason);
    if (first) reloadUnlessRepeated(reason);
  }
}

console.debug('HMR runtime loaded', '$ADDR');
// The dev server tells connections apart by this id.
const clientId = crypto.randomUUID();
const addr = new URL('ws://$ADDR');
addr.searchParams.set('clientId', clientId);

const socket = new WebSocket(addr);

/** @type {InstanceType<BaseDevRuntime>} */
const runtime = (/** @type {any} */ (globalThis)).__rolldown_runtime__ ??=
  new DefaultDevRuntime(clientId);

/** @param {MessageEvent} event */
socket.onmessage = (event) => {
  const data = JSON.parse(event.data);
  console.debug('Received message:', data);
  if (data.type === 'connected') {
    // Server acknowledged the connection
    console.debug('[hmr]: Connection established with server');
  } else if (data.type === 'hmr:update') {
    // This runtime has no boundary walk, so it cannot apply an update. It marks the modules
    // stale, so a lazy payload that arrives late cannot install old factories, and then reloads.
    // A node process cannot reload: its dev server restarts it.
    runtime.markStale(data.staleIds, data.gen);
    if (typeof location !== 'undefined') {
      location.reload();
    } else {
      console.debug('[hmr]: Update received, waiting for a restart');
    }
  } else if (data.type === 'hmr:reload') {
    reload('the server sent a reload');
  }
};
