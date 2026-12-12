// Minimal zero-bundler AudioWorkletProcessor for aethergate-web.
// Supports both SharedArrayBuffer (lock-free SPSC ring) and MessagePortTransfer (recycled slabs).
class AethergateWorkletProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const opts = (options && options.processorOptions) || {};
    this.mode = opts.mode || "message-port"; // "sab" | "message-port"
    this.channels = opts.channels || 2;
    this.sabMeta = opts.sab ? new Int32Array(opts.sab, 0, 4) : null;
    this.sabSamples = opts.sab ? new Float32Array(opts.sab, 16) : null;
    this.pendingSlabs = [];
    this.underruns = 0;

    this.port.onmessage = (ev) => {
      const msg = ev.data;
      if (msg && msg.type === "slab" && msg.buffer instanceof ArrayBuffer) {
        this.pendingSlabs.push(new Float32Array(msg.buffer));
      }
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0];
    if (!out || out.length === 0) return true;
    const frames = out[0].length;

    if (this.mode === "sab" && this.sabMeta && this.sabSamples) {
      const cap = this.sabSamples.length;
      const w = Atomics.load(this.sabMeta, 0);
      let r = Atomics.load(this.sabMeta, 1);
      const avail = (w - r) >>> 0;
      const needed = frames * this.channels;
      if (avail < needed) {
        this.underruns++;
        for (let c = 0; c < out.length; c++) out[c].fill(0);
        return true;
      }
      for (let f = 0; f < frames; f++) {
        for (let c = 0; c < out.length; c++) {
          out[c][f] = this.sabSamples[(r + f * this.channels + c) % cap];
        }
      }
      Atomics.store(this.sabMeta, 1, (r + needed) | 0);
      return true;
    }

    const slab = this.pendingSlabs.shift();
    if (!slab) {
      this.underruns++;
      for (let c = 0; c < out.length; c++) out[c].fill(0);
      return true;
    }
    for (let f = 0; f < frames; f++) {
      for (let c = 0; c < out.length; c++) {
        out[c][f] = slab[f * this.channels + c] || 0;
      }
    }
    // Return slab buffer to Worker/main thread for zero-alloc recycling
    this.port.postMessage({ type: "recycle", buffer: slab.buffer }, [slab.buffer]);
    return true;
  }
}

registerProcessor("aethergate-worklet", AethergateWorkletProcessor);
