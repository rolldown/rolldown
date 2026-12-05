import { isMainThread } from 'node:worker_threads';
import { getRuntimeCapabilities, markProcessExiting } from './binding.cjs';

// See "Process exit" in internal-docs/async-runtime/implementation.md.
if (!import.meta.browserBuild && isMainThread && getRuntimeCapabilities().target === 'native') {
  process.once('exit', () => {
    // Electron emits `exit` when a renderer's context goes away and the process lives on.
    if ((process as { _exiting?: boolean })._exiting) {
      markProcessExiting();
    }
  });
}
