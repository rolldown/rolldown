declare global {
  interface ImportMeta {
    browserBuild?: boolean;
    rolldownPackage?: { name: string; version: string };
  }
}

export {};
