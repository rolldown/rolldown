import { createRequire } from 'node:module';
import os from 'node:os';
import {
  ACTIVE_SIZE,
  BUFFER_SIZE,
  COMMITTED_START_POINTER_POS,
  IS_TS_FLAG_POS,
  SOURCE_PADDING,
  // @ts-ignore
} from 'oxc-parser/src-js/generated/constants.js';
import * as bindingNamespace from '../binding.cjs';
import type {
  ParseResult as BindingParseResult,
  ParserOptions as BindingParserOptions,
} from '../binding.cjs';

interface RawTransferBinding {
  rawTransferSupported?: () => boolean;
  createBuffer?: () => ArrayBuffer;
  commitBuffer?: (buffer: ArrayBuffer, startPos: number) => void;
  parseRawSync?: (
    filename: string,
    buffer: ArrayBuffer,
    sourceStartPos: number,
    sourceByteLen: number,
    options?: BindingParserOptions | null,
  ) => void;
  parseRaw?: (
    filename: string,
    buffer: ArrayBuffer,
    sourceStartPos: number,
    sourceByteLen: number,
    options?: BindingParserOptions | null,
  ) => Promise<void>;
}

interface RawTransferBuffer extends Uint8Array<ArrayBuffer> {
  int32: Int32Array;
  float64: Float64Array;
  committedStartView: Int32Array;
}

interface DeserializerModule {
  deserialize: (
    buffer: RawTransferBuffer,
    sourceText: string,
    sourceStartPos: number,
    sourceByteLen: number,
  ) => BindingParseResult;
  resetBuffer: () => void;
}

const ONE_GIB = 1 << 30;
const CLEAR_BUFFERS_TIMEOUT = 10_000;
const DESERIALIZER_NAMES = ['ts', 'js', 'ts_range', 'js_range'] as const;
// `build.ts` rewrites this to the bundled `dist/shared/deserialize-*.cjs` files.
const DESERIALIZER_SPECIFIER_TEMPLATE = 'oxc-parser/src-js/generated/deserialize/__NAME__.js';

let rawTransferIsSupported: boolean | null = null;
let bufferAllocationFailed = false;
let localRequire: NodeJS.Require | null = null;
let textEncoder: TextEncoder | null = null;

const deserializers: Array<DeserializerModule | null> = [null, null, null, null];
const buffers: RawTransferBuffer[] = [];
const oldBuffers: Array<WeakRef<RawTransferBuffer>> = [];
let clearBuffersTimeout: ReturnType<typeof setTimeout> | null = null;

let availableCores = -1;
const queue: Array<() => void> = [];

function getNativeBinding(): RawTransferBinding {
  const mod = bindingNamespace as RawTransferBinding & { default?: RawTransferBinding };
  return mod.default ?? mod;
}

export function isRawTransferSupported(): boolean {
  if (rawTransferIsSupported === null) {
    const binding = getNativeBinding();
    rawTransferIsSupported =
      typeof binding.rawTransferSupported === 'function' &&
      typeof binding.createBuffer === 'function' &&
      typeof binding.commitBuffer === 'function' &&
      typeof binding.parseRawSync === 'function' &&
      typeof binding.parseRaw === 'function' &&
      typeof Buffer !== 'undefined' &&
      typeof Buffer.prototype.utf8Slice === 'function' &&
      typeof Buffer.prototype.latin1Slice === 'function' &&
      binding.rawTransferSupported();
  }
  return rawTransferIsSupported;
}

export function canAutoUseRawTransfer(): boolean {
  return !bufferAllocationFailed && isRawTransferSupported();
}

function loadDeserializer(index: number): DeserializerModule {
  let mod = deserializers[index];
  if (mod === null) {
    localRequire ??= createRequire(import.meta.url);
    const specifier = DESERIALIZER_SPECIFIER_TEMPLATE.replace(
      '__NAME__',
      DESERIALIZER_NAMES[index],
    );
    mod = deserializers[index] = localRequire(specifier) as DeserializerModule;
  }
  return mod;
}

function createBuffer(binding: RawTransferBinding): RawTransferBuffer {
  const arrayBuffer = binding.createBuffer!();
  const buffer = new Uint8Array(arrayBuffer, 0, BUFFER_SIZE) as RawTransferBuffer;
  buffer.int32 = new Int32Array(arrayBuffer, 0, BUFFER_SIZE / 4);
  buffer.float64 = new Float64Array(arrayBuffer, 0, BUFFER_SIZE / 8);
  buffer.committedStartView = new Int32Array(arrayBuffer, COMMITTED_START_POINTER_POS, 1);
  return buffer;
}

function clearBuffersCache(): void {
  clearBuffersTimeout = null;
  for (const buffer of buffers) {
    oldBuffers.push(new WeakRef(buffer));
  }
  buffers.length = 0;
}

function returnBufferToCache(buffer: RawTransferBuffer): void {
  buffers.push(buffer);
  if (clearBuffersTimeout !== null) clearTimeout(clearBuffersTimeout);
  clearBuffersTimeout = setTimeout(clearBuffersCache, CLEAR_BUFFERS_TIMEOUT);
  clearBuffersTimeout.unref();
}

interface PreparedBuffer {
  buffer: RawTransferBuffer;
  sourceStartPos: number;
  sourceByteLen: number;
}

function prepareRaw(
  binding: RawTransferBinding,
  sourceText: string,
  required: boolean,
): PreparedBuffer | null {
  const maxSourceByteLen = sourceText.length * 3;
  if (maxSourceByteLen > ONE_GIB) {
    if (required) throw new Error('Source text is too long');
    return null;
  }

  if (clearBuffersTimeout !== null) {
    clearTimeout(clearBuffersTimeout);
    clearBuffersTimeout = null;
  }

  if (oldBuffers.length > 0) {
    const revived: RawTransferBuffer[] = [];
    for (const ref of oldBuffers) {
      const buf = ref.deref();
      if (buf !== undefined) revived.push(buf);
    }
    oldBuffers.length = 0;
    if (revived.length > 0) buffers.unshift(...revived);
  }

  let buffer: RawTransferBuffer;
  if (buffers.length > 0) {
    buffer = buffers.pop()!;
  } else {
    try {
      buffer = createBuffer(binding);
    } catch (err) {
      if (required) throw err;
      bufferAllocationFailed = true;
      return null;
    }
  }

  const sourceStartPos = ACTIVE_SIZE - SOURCE_PADDING - maxSourceByteLen;
  const committedStartPos = buffer.committedStartView[0];
  if (sourceStartPos < committedStartPos) {
    try {
      binding.commitBuffer!(buffer.buffer, sourceStartPos);
    } catch (err) {
      if (required) throw err;
      bufferAllocationFailed = true;
      return null;
    }
  }

  textEncoder ??= new TextEncoder();
  const sourceBuffer = new Uint8Array(buffer.buffer, sourceStartPos, maxSourceByteLen);
  const { read, written: sourceByteLen } = textEncoder.encodeInto(sourceText, sourceBuffer);
  if (read !== sourceText.length) {
    returnBufferToCache(buffer);
    if (required) throw new Error('Failed to write source text into buffer');
    return null;
  }

  return { buffer, sourceStartPos, sourceByteLen };
}

function deserialize(
  buffer: RawTransferBuffer,
  sourceText: string,
  sourceStartPos: number,
  sourceByteLen: number,
  options: BindingParserOptions | null | undefined,
  required: boolean,
): BindingParseResult | null {
  const isJs = buffer[IS_TS_FLAG_POS] === 0;
  const range = Boolean(options?.range);
  const deserializer = loadDeserializer(+isJs | (+range << 1));

  let data: BindingParseResult;
  try {
    data = deserializer.deserialize(buffer, sourceText, sourceStartPos, sourceByteLen);
  } catch (err) {
    deserializer.resetBuffer();
    returnBufferToCache(buffer);
    if (!required && err instanceof RangeError) return null;
    throw err;
  }

  if (isJs) {
    const hashbang = data.program.hashbang;
    if (hashbang !== null && hashbang !== undefined) {
      data.comments.unshift(
        range
          ? ({
              type: 'Line',
              value: hashbang.value,
              start: hashbang.start,
              end: hashbang.end,
              range: (hashbang as { range?: [number, number] }).range,
            } as BindingParseResult['comments'][number])
          : {
              type: 'Line',
              value: hashbang.value,
              start: hashbang.start,
              end: hashbang.end,
            },
      );
    }
  }

  returnBufferToCache(buffer);
  return data;
}

export function parseSyncRaw(
  filename: string,
  sourceText: string,
  options: BindingParserOptions | null | undefined,
  required: boolean,
): BindingParseResult | null {
  const binding = getNativeBinding();
  const prepared = prepareRaw(binding, sourceText, required);
  if (prepared === null) return null;

  const { buffer, sourceStartPos, sourceByteLen } = prepared;
  binding.parseRawSync!(filename, buffer.buffer, sourceStartPos, sourceByteLen, options);
  return deserialize(buffer, sourceText, sourceStartPos, sourceByteLen, options, required);
}

function acquireCore(): Promise<void> | undefined {
  if (availableCores === -1) {
    availableCores = os.availableParallelism();
  }
  if (availableCores === 0) {
    return new Promise((resolve) => {
      queue.push(resolve);
    });
  }
  availableCores--;
  return undefined;
}

function releaseCore(): void {
  if (queue.length > 0) {
    queue.shift()!();
  } else {
    availableCores++;
  }
}

export async function parseAsyncRaw(
  filename: string,
  sourceText: string,
  options: BindingParserOptions | null | undefined,
  required: boolean,
): Promise<BindingParseResult | null> {
  const wait = acquireCore();
  if (wait !== undefined) await wait;

  try {
    const binding = getNativeBinding();
    const prepared = prepareRaw(binding, sourceText, required);
    if (prepared === null) return null;

    const { buffer, sourceStartPos, sourceByteLen } = prepared;
    await binding.parseRaw!(filename, buffer.buffer, sourceStartPos, sourceByteLen, options);
    return deserialize(buffer, sourceText, sourceStartPos, sourceByteLen, options, required);
  } finally {
    releaseCore();
  }
}
