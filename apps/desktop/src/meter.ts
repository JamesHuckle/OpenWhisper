// The recording meter: one input (an analyser on the browser capture's
// source, or the macOS microphone's newest samples) and one animation loop
// that feeds both the scrolling bars and the silence check.
// It listens in the capture's own audio context: a context of its own opened
// the speakers, which woke Bluetooth headphones and froze the page for about
// a second on every recording.
export const METER_SLICES = 20;
export const SILENT_THRESHOLD = 14;
// The silence check reads the newest 256 samples of the analyser's window.
const SILENCE_WINDOW = 256;
// Samples the meter reads each frame: the browser analyser's default window.
const METER_WINDOW = 2048;

/** The newest METER_WINDOW samples, as bytes centred on 128 (as an AnalyserNode gives them). */
export type MeterInput = {
  read: (samples: Uint8Array<ArrayBuffer>) => void;
  release: () => void;
};

/** Reads a browser capture's microphone node through one analyser in its own context. */
export function analyserMeterInput(source: AudioNode): MeterInput {
  const analyser = source.context.createAnalyser();
  source.connect(analyser);
  return {
    read: (samples) => analyser.getByteTimeDomainData(samples),
    release() {
      try {
        source.disconnect(analyser);
      } catch {
        // Stopping the capture already disconnected the source.
      }
    },
  };
}

/** Keeps the newest samples of 16-bit PCM chunks, for a capture with no audio node (the macOS microphone). */
export function pcmMeterInput(): MeterInput & { push: (chunk: ArrayBuffer) => void } {
  const newest = new Uint8Array(METER_WINDOW).fill(128);
  return {
    push(chunk) {
      const samples = new Int16Array(chunk);
      const count = Math.min(samples.length, METER_WINDOW);
      newest.copyWithin(0, count);
      for (let i = 0; i < count; i++) newest[METER_WINDOW - count + i] = 128 + (samples[samples.length - count + i] >> 8);
    },
    read: (samples) => samples.set(newest),
    release: () => undefined,
  };
}

export type MeterView = {
  // Bar values, oldest first: 255 minus each frame's sample range.
  draw: (history: readonly number[]) => void;
  isRecording: () => boolean;
  setSilent: (silent: boolean) => void;
};

export function sampleRange(samples: Uint8Array): number {
  let min = 255;
  let max = 0;
  for (const value of samples) {
    if (value < min) min = value;
    if (value > max) max = value;
  }
  return max - min;
}

// Starts the loop on the next frame; returns the function that stops it.
export function startMeter(input: MeterInput, view: MeterView): () => void {
  const data = new Uint8Array(METER_WINDOW);
  // The bars read the oldest half of the window.
  const bars = data.subarray(0, METER_WINDOW / 2);
  const recent = data.subarray(-SILENCE_WINDOW);
  const history: number[] = [];

  function tick() {
    input.read(data);
    history.push(255 - sampleRange(bars));
    if (history.length > METER_SLICES) history.shift();
    view.draw(history);
    if (view.isRecording()) view.setSilent(sampleRange(recent) < SILENT_THRESHOLD);
    frameId = requestAnimationFrame(tick);
  }
  let frameId = requestAnimationFrame(tick);

  return () => {
    cancelAnimationFrame(frameId);
    input.release();
  };
}
