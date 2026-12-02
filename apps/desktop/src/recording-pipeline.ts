import type { InvokeArgs, InvokeOptions } from "@tauri-apps/api/core";

/** Raw PCM bytes on their way to a WAV file or a Live session. */
export type AudioChunk = ArrayBuffer | Uint8Array;

export type AudioChunkUploader = (id: string, chunk: AudioChunk) => Promise<unknown>;

/** The shape of Tauri's invoke, so tests can pass a fake. */
export type Invoke = (
  command: string,
  args?: InvokeArgs,
  options?: InvokeOptions,
) => Promise<unknown>;

// Which header names the recording or session an audio chunk belongs to.
const AUDIO_CHUNK_ID_HEADERS = {
  recording_append_chunk: "recording-id",
  worker_append_audio_chunk: "session-id",
} as const;

export type AudioChunkCommand = keyof typeof AUDIO_CHUNK_ID_HEADERS;

/**
 * Sends audio to the shell as raw bytes, with its recording or session id in
 * a header. The page never turns audio into base64 text: the shell writes the
 * bytes to the WAV file as they are, and sends Live audio on to OpenAI.
 */
export async function sendAudioChunk(
  invoke: Invoke,
  command: AudioChunkCommand,
  id: string,
  chunk: AudioChunk,
): Promise<void> {
  await invoke(command, chunk, { headers: { [AUDIO_CHUNK_ID_HEADERS[command]]: id } });
}

/** Joins captured audio parts into one chunk, in order. */
export function joinAudioParts(parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  const combined = new Uint8Array(parts.reduce((bytes, part) => bytes + part.byteLength, 0));
  let offset = 0;
  for (const part of parts) {
    combined.set(part, offset);
    offset += part.byteLength;
  }
  return combined;
}

/**
 * Keeps audio captured before its WAV file or Live session exists, then
 * uploads every chunk serially. Serial uploads make the byte order
 * independent of IPC latency. Each WAV file and each Live session gets its
 * own queue, so one's uploads and failures never reach another.
 */
export class AudioUploadQueue {
  private id: string | null = null;
  private buffered: AudioChunk[] = [];
  private uploadTail: Promise<void> = Promise.resolve();
  private firstError: unknown = null;

  constructor(private readonly upload: AudioChunkUploader) {}

  append(chunk: AudioChunk): void {
    if (chunk.byteLength === 0) return;
    if (!this.id) {
      this.buffered.push(chunk);
      return;
    }
    this.scheduleUpload(this.id, chunk);
  }

  /** Names the recording or session the audio goes to, and sends what waited. */
  attach(id: string): void {
    if (this.id && this.id !== id) {
      throw new Error("An audio queue cannot be attached to two recordings or sessions");
    }
    this.id = id;
    const openingAudio = this.buffered.splice(0);
    for (const chunk of openingAudio) this.scheduleUpload(id, chunk);
  }

  /** Waits for every upload queued so far; rejects with the first that failed. */
  async drain(): Promise<void> {
    await this.uploadTail;
    if (this.firstError !== null) throw this.firstError;
  }

  private scheduleUpload(id: string, chunk: AudioChunk): void {
    this.uploadTail = this.uploadTail
      .then(async () => {
        await this.upload(id, chunk);
      })
      .catch((error) => {
        if (this.firstError === null) this.firstError = error;
      });
  }
}
