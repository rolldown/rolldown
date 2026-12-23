# Entry Chunk

An entry chunk is the output file that exposes an entry’s exports or runs its top-level code. It can import other chunks. For example, `dist/reading.mjs` can export `minutesToRead` while loading the word counter from a shared chunk. See [Core Concepts](/guide/core-concepts).
