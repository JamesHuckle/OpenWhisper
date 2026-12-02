import { describe, expect, it } from "vitest";
import {
  AudioUploadQueue,
  joinAudioParts,
  sendAudioChunk,
  type AudioChunk,
  type Invoke,
} from "./recording-pipeline";

function chunk(value: number): ArrayBuffer {
  return Uint8Array.of(value).buffer;
}

function valueOf(buffer: AudioChunk): number {
  return new Uint8Array(buffer)[0];
}

async function settle() {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}

describe("recording startup latency contracts", () => {
  it("retains opening audio while worker startup is arbitrarily delayed", async () => {
    const uploaded: string[] = [];
    const queue = new AudioUploadQueue(async (sessionId, buffer) => {
      uploaded.push(`${sessionId}:${Array.from(new Uint8Array(buffer)).join(",")}`);
    });

    queue.append(Uint8Array.of(1, 2).buffer);
    queue.append(new ArrayBuffer(0));
    queue.append(chunk(3));
    await settle();

    expect(uploaded).toEqual([]);

    queue.attach("cold-worker");
    await queue.drain();

    expect(uploaded).toEqual(["cold-worker:1,2", "cold-worker:3"]);
  });

  it("preserves capture order across slow IPC and chunks arriving after startup", async () => {
    const uploaded: number[] = [];
    let releaseFirstUpload!: () => void;
    const firstUploadGate = new Promise<void>((resolve) => {
      releaseFirstUpload = resolve;
    });
    const queue = new AudioUploadQueue(async (_sessionId, buffer) => {
      const value = valueOf(buffer);
      if (value === 1) await firstUploadGate;
      uploaded.push(value);
    });

    queue.append(chunk(1));
    queue.append(chunk(2));
    queue.attach("realtime-websocket");
    queue.append(chunk(3));
    await Promise.resolve();

    expect(uploaded).toEqual([]);
    releaseFirstUpload();
    await queue.drain();

    expect(uploaded).toEqual([1, 2, 3]);
  });

  it("waits for the last audio to reach its recording before finalization", async () => {
    const uploaded: string[] = [];
    let releaseLastUpload!: () => void;
    const lastUploadGate = new Promise<void>((resolve) => {
      releaseLastUpload = resolve;
    });
    const queue = new AudioUploadQueue(async (sessionId, buffer) => {
      if (valueOf(buffer) === 9) await lastUploadGate;
      uploaded.push(`${sessionId}:${valueOf(buffer)}`);
    });

    queue.attach("release-during-startup");
    queue.append(chunk(8));
    queue.append(chunk(9));
    let drained = false;
    const draining = queue.drain().then(() => {
      drained = true;
    });
    await settle();
    expect(drained).toBe(false);
    expect(uploaded).toEqual(["release-during-startup:8"]);

    releaseLastUpload();
    await draining;
    expect(uploaded).toEqual(["release-during-startup:8", "release-during-startup:9"]);
  });

  it("fails a recording whose own audio upload fails", async () => {
    const queue = new AudioUploadQueue(async () => {
      throw new Error("shell rejected the chunk");
    });

    queue.attach("broken-recording");
    queue.append(chunk(1));

    await expect(queue.drain()).rejects.toThrow("shell rejected the chunk");
  });

  it("sends batched audio to the shell as the same raw bytes, in order", async () => {
    const calls: { command: string; bytes: number[]; headers: unknown }[] = [];
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });
    const invoke: Invoke = async (command, args, options) => {
      // Raw bytes, not a JSON object holding base64 text.
      expect(args instanceof Uint8Array || args instanceof ArrayBuffer).toBe(true);
      const bytes = Array.from(new Uint8Array(args as ArrayBuffer | Uint8Array));
      // The first batch is slow to save; the second still waits for it.
      if (bytes[0] === 1) await firstGate;
      calls.push({ command, bytes, headers: options?.headers });
    };

    // The backup gets each batch, joined from the captured parts, in order,
    // through its own queue.
    const backupQueue = new AudioUploadQueue((recordingId, chunk) =>
      sendAudioChunk(invoke, "recording_append_chunk", recordingId, chunk),
    );
    backupQueue.attach("recording-1");
    for (const parts of [[Uint8Array.of(1, 2), Uint8Array.of(3)], [Uint8Array.of(4, 255)]]) {
      backupQueue.append(joinAudioParts(parts));
    }
    // A Live session gets the same batches through its queue.
    const queue = new AudioUploadQueue((sessionId, buffer) =>
      sendAudioChunk(invoke, "worker_append_audio_chunk", sessionId, buffer),
    );
    queue.append(Uint8Array.of(5, 6).buffer);
    queue.attach("session-1");
    queue.append(Uint8Array.of(7).buffer);

    await settle();
    releaseFirst();
    await backupQueue.drain();
    await queue.drain();

    const backup = calls.filter((call) => call.command === "recording_append_chunk");
    const live = calls.filter((call) => call.command === "worker_append_audio_chunk");
    expect(backup).toEqual([
      { command: "recording_append_chunk", bytes: [1, 2, 3], headers: { "recording-id": "recording-1" } },
      { command: "recording_append_chunk", bytes: [4, 255], headers: { "recording-id": "recording-1" } },
    ]);
    expect(live).toEqual([
      { command: "worker_append_audio_chunk", bytes: [5, 6], headers: { "session-id": "session-1" } },
      { command: "worker_append_audio_chunk", bytes: [7], headers: { "session-id": "session-1" } },
    ]);
  });
});
