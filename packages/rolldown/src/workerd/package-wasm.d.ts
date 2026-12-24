// The package's own Wasm export, which `start-default-instance-workerd.ts` imports.
declare module '@rolldown/workerd/rolldown.wasm' {
  const wasmModule: WebAssembly.Module;
  export default wasmModule;
}
