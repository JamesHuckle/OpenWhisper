#!/usr/bin/env node
// Audio continuity report: finds dropped or stuttered audio in 16-bit PCM WAV recordings.
// Usage: node scripts/audio-continuity-report.mjs <recording folder | audio.wav>...
// For each WAV it reports
//   - audio seconds (from the sample count) beside wall-clock seconds (metadata createdAtMs to the WAV's last write),
//   - holes: runs of 5 ms or more of exact zero samples with sound on both sides (a lost chunk padded with silence),
//   - repeats: a block of 256+ samples identical to the block just before it (a replayed buffer),
//   - jumps: one-sample steps larger than half of full scale (a splice between two unrelated chunks).
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const minimumHoleMilliseconds = 5;
const repeatBlockLengths = [256, 512, 1024, 2048, 2229, 4096];
const jumpThreshold = 16384;

export function parseWav(bytes) {
  if (bytes.toString("ascii", 0, 4) !== "RIFF" || bytes.toString("ascii", 8, 12) !== "WAVE") throw new Error("not a WAV file");
  let offset = 12, format = null, data = null;
  while (offset + 8 <= bytes.length) {
    const id = bytes.toString("ascii", offset, offset + 4);
    const size = bytes.readUInt32LE(offset + 4);
    const body = offset + 8;
    if (id === "fmt ") format = { channels: bytes.readUInt16LE(body + 2), sampleRate: bytes.readUInt32LE(body + 4), bitsPerSample: bytes.readUInt16LE(body + 14) };
    if (id === "data") { data = bytes.subarray(body, Math.min(bytes.length, body + (size || bytes.length))); break; }
    offset = body + size + (size % 2);
  }
  if (!format || !data) throw new Error("WAV is missing fmt or data chunk");
  if (format.bitsPerSample !== 16) throw new Error(`only 16-bit PCM is supported, got ${format.bitsPerSample}`);
  const frames = Math.floor(data.length / 2 / format.channels);
  const samples = new Int16Array(frames);
  for (let i = 0; i < frames; i++) samples[i] = data.readInt16LE(i * 2 * format.channels);
  return { ...format, samples };
}

export function findDiscontinuities(samples, sampleRate) {
  const events = [];
  const firstSound = samples.findIndex((s) => s !== 0);
  if (firstSound < 0) return events;
  let lastSound = samples.length - 1;
  while (samples[lastSound] === 0) lastSound--;
  const minimumHoleSamples = Math.round(sampleRate * minimumHoleMilliseconds / 1000);
  let runStart = -1;
  for (let i = firstSound; i <= lastSound; i++) {
    if (samples[i] === 0) { if (runStart < 0) runStart = i; continue; }
    if (runStart >= 0 && i - runStart >= minimumHoleSamples) events.push({ kind: "hole", atSeconds: runStart / sampleRate, milliseconds: (i - runStart) * 1000 / sampleRate });
    runStart = -1;
    if (i > firstSound && Math.abs(samples[i] - samples[i - 1]) > jumpThreshold) events.push({ kind: "jump", atSeconds: i / sampleRate, milliseconds: 0 });
  }
  for (const blockLength of repeatBlockLengths) {
    let matchRun = 0;
    for (let i = blockLength; i < samples.length; i++) {
      matchRun = samples[i] === samples[i - blockLength] && samples[i] !== 0 ? matchRun + 1 : 0;
      if (matchRun === blockLength) {
        events.push({ kind: "repeat", atSeconds: (i - blockLength + 1) / sampleRate, milliseconds: blockLength * 1000 / sampleRate });
        matchRun = 0;
      }
    }
  }
  return events.sort((a, b) => a.atSeconds - b.atSeconds);
}

function wallClockSeconds(wavPath) {
  const metadataPath = path.join(path.dirname(wavPath), "metadata.json");
  if (!fs.existsSync(metadataPath)) return null;
  const { createdAtMs } = JSON.parse(fs.readFileSync(metadataPath, "utf8"));
  return createdAtMs ? (fs.statSync(wavPath).mtimeMs - createdAtMs) / 1000 : null;
}

export function reportRecording(wavPath) {
  const wav = parseWav(fs.readFileSync(wavPath));
  const audioSeconds = wav.samples.length / wav.sampleRate;
  const wallSeconds = wallClockSeconds(wavPath);
  const events = findDiscontinuities(wav.samples, wav.sampleRate);
  const count = (kind) => events.filter((e) => e.kind === kind).length;
  return {
    file: wavPath, sampleRate: wav.sampleRate, audioSeconds, wallSeconds,
    missingMilliseconds: wallSeconds == null ? null : Math.round((wallSeconds - audioSeconds) * 1000),
    holes: count("hole"), repeats: count("repeat"), jumps: count("jump"), events,
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const inputs = process.argv.slice(2);
  if (!inputs.length) { console.error("usage: audio-continuity-report.mjs <recording folder | audio.wav>..."); process.exit(2); }
  console.log("recording | rate Hz | audio s | wall s | missing ms | holes | repeats | jumps | first events");
  for (const input of inputs) {
    const wavPath = fs.statSync(input).isDirectory() ? path.join(input, "audio.wav") : input;
    try {
      const r = reportRecording(wavPath);
      const first = r.events.slice(0, 4).map((e) => `${e.kind}@${e.atSeconds.toFixed(2)}s${e.milliseconds ? `/${e.milliseconds.toFixed(0)}ms` : ""}`).join(" ");
      console.log([path.basename(path.dirname(wavPath)).slice(0, 8), r.sampleRate, r.audioSeconds.toFixed(2), r.wallSeconds?.toFixed(2) ?? "-", r.missingMilliseconds ?? "-", r.holes, r.repeats, r.jumps, first].join(" | "));
    } catch (error) {
      console.log(`${input} | error: ${error.message}`);
    }
  }
}
