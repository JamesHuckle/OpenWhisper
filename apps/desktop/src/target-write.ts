import { errorMessage } from "./error-message";
import type { Invoke } from "./recording-pipeline";

/**
 * Result of writing dictated text into the field that was focused when the
 * recording started (the native `type_to_target` and `insert_final_text`
 * commands). The native side checks that field before every write.
 * `reason` (why text was stopped or copied) is sent only with `stopped` and
 * `copied`.
 */
export type TargetWrite = {
  outcome: "typed" | "stopped" | "replaced" | "pasted" | "kept" | "copied";
  reason?: string;
};

/**
 * The short notice shown after the final transcript is written, or null when
 * the text landed in the field as asked: a successful dictation stays quiet,
 * and notices are kept for when the transcript was only copied.
 */
export function finalWriteNotice(write: TargetWrite): string | null {
  switch (write.outcome) {
    case "replaced":
    case "kept":
    case "pasted":
      return null;
    default:
      switch (write.reason) {
        case "password_field":
          return "Not typed into a password field. Transcript copied";
        case "window_changed":
          return "You switched windows, so the transcript was copied";
        case "no_target":
          return "No text field to paste into. Transcript copied";
        case "shortcut_held":
          return "A shortcut key was held, so the transcript was copied";
        default:
          return "Transcript copied to clipboard";
      }
  }
}

/** What delivering a finished transcript needs from the page. */
export type FinalTranscriptDelivery = {
  invoke: Invoke;
  transcript: string;
  /** Paste into the locked field; otherwise copy to the clipboard. */
  paste: boolean;
  /** False once a cancel or a new recording takes the session over. */
  owned: () => boolean;
  /** True when the app saved the transcript with its recording, so the history card keeps it. */
  saved: boolean;
  /** Resolves once live typing into the field has finished. */
  liveTypingDone: () => Promise<unknown>;
  notify: (message: string, durationMs: number) => void;
  log: (message: string) => void;
};

/**
 * Copies or pastes a finished transcript the app has already tried to save.
 * A transcript the service returned is never thrown away because a later step
 * failed: the user is told it could not be pasted and can copy it from the
 * history card, without paying to transcribe the recording again.
 */
export async function deliverFinalTranscript(steps: FinalTranscriptDelivery): Promise<void> {
  const { invoke, transcript, owned, saved, notify, log } = steps;
  if (!owned()) return;
  await steps.liveTypingDone();
  if (!owned()) return;
  try {
    if (!steps.paste) {
      await invoke("copy_to_clipboard", { text: transcript });
      notify("Transcript copied to clipboard", 3000);
    } else {
      const write = (await invoke("insert_final_text", { text: transcript })) as TargetWrite;
      const notice = finalWriteNotice(write);
      if (notice) notify(notice, 5000);
    }
  } catch (error) {
    log(`final transcript delivery failed=${errorMessage(error, "unknown error")}`);
    // A saved transcript has a Copy button on its recording in the menu. One
    // that could not be saved has none; its recording shows Transcribe instead.
    const step = steps.paste ? "paste" : "copy";
    notify(
      saved
        ? `Transcript saved; could not ${step} it. Copy it from the menu`
        : `Transcript not saved; could not ${step} it. Transcribe it again from the menu`,
      6000,
    );
  }
}
