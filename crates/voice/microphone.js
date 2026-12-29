// Passes the microphone sound on in mono blocks, the average of all channels.
registerProcessor('mic', class extends AudioWorkletProcessor {
  constructor() { super(); this.buf = new Float32Array(2048); this.n = 0; }
  process([chans]) {
    if (!chans.length) return true;
    for (let i = 0; i < chans[0].length; i++) {
      let v = 0;
      for (const c of chans) v += c[i];
      this.buf[this.n++] = v / chans.length;
      if (this.n === this.buf.length) { this.port.postMessage(this.buf.slice()); this.n = 0; }
    }
    return true;
  }
});
