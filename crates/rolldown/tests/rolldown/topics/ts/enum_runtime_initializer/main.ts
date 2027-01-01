import assert from 'node:assert/strict';

function next(): number {
  return Status.Start + 1;
}

enum Status {
  Start = Number('41'),
  End = next(),
}

assert.strictEqual(Status.End, 42);

namespace Protocol {
  export enum Code {
    Ready = 1,
    Active = readReady() + 1,
  }
}

function readReady(): number {
  return Protocol.Code.Ready;
}

assert.strictEqual(Protocol.Code.Active, 2);
