// JSON-RPC over the program's input and output, framed as in the Language Server Protocol.
"use strict";

const { CancellationTokenSource } = require("./types.cjs");

const LARGEST = 128 * 1024 * 1024;
const NOT_FOUND = -32601;
const CANCELLED = -32800;

class Connection {
  /** `handlers`: what to do with each method; it is given the parameters and a token. */
  constructor(input, write, handlers) {
    this.write = write;
    this.handlers = handlers;
    this.next = 1;
    /** Our requests that wait for an answer. */
    this.waiting = new Map();
    /** The editor's requests that are being worked on. */
    this.working = new Map();
    this.chunks = [];
    this.size = 0;
    /** Bytes needed before looking again; the length of the body once it is known. */
    this.body = -1;
    input.on("data", (chunk) => this.take(chunk));
  }

  take(chunk) {
    this.chunks.push(chunk);
    this.size += chunk.length;
    while (true) {
      if (this.body < 0) {
        const all = this.joined();
        const end = all.indexOf("\r\n\r\n");
        if (end < 0) return;
        this.body = Number(/Content-Length: (\d+)/i.exec(all.toString("latin1", 0, end))?.[1]);
        // Nothing after this could be understood.
        if (!(this.body <= LARGEST)) process.exit(1);
        this.drop(end + 4);
      }
      // A large message comes in many pieces: they are put together once.
      if (this.size < this.body) return;
      const text = this.joined().toString("utf8", 0, this.body);
      this.drop(this.body);
      this.body = -1;
      this.receive(JSON.parse(text));
    }
  }

  joined() {
    if (this.chunks.length !== 1) this.chunks = [Buffer.concat(this.chunks)];
    return this.chunks[0];
  }

  drop(bytes) {
    this.chunks = [this.joined().subarray(bytes)];
    this.size -= bytes;
  }

  receive(message) {
    const { id, method, params } = message;
    if (method === undefined) {
      const waiting = this.waiting.get(id);
      this.waiting.delete(id);
      if (message.error) waiting?.reject(new Error(message.error.message));
      else waiting?.resolve(message.result);
    } else if (method === "$/cancelRequest") {
      this.working.get(params.id)?.cancel();
    } else if (id === undefined) {
      this.handlers[method]?.(params);
    } else {
      this.answer(id, method, params);
    }
  }

  async answer(id, method, params) {
    const handler = this.handlers[method];
    if (!handler) return this.send({ id, error: { code: NOT_FOUND, message: `no ${method}` } });
    const source = new CancellationTokenSource();
    this.working.set(id, source);
    let answer;
    try {
      answer = { id, result: (await handler(params, source.token)) ?? null };
    } catch (error) {
      answer = { id, error: { code: -32000, message: String(error?.message ?? error) } };
    }
    this.working.delete(id);
    if (source.token.isCancellationRequested) {
      answer = { id, error: { code: CANCELLED, message: "cancelled" } };
    }
    this.send(answer);
  }

  request(method, params) {
    return new Promise((resolve, reject) => {
      const id = this.next++;
      this.waiting.set(id, { resolve, reject });
      this.send({ id, method, params });
    });
  }

  notify(method, params) {
    this.send({ method, params });
  }

  send(message) {
    const body = Buffer.from(JSON.stringify({ jsonrpc: "2.0", ...message }));
    this.write(Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`), body]));
  }
}

module.exports = { Connection };
