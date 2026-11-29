import { useCallback, useEffect, useRef, useState } from "react";

/** Heights in pixels of the seven placeholder bars the website's microphone pills animate. */
export const WAVE_HEIGHTS = [4, 8, 11, 7, 10, 5, 8];

function stopTracks(stream: MediaStream | null) {
  stream?.getTracks().forEach((t) => t.stop());
}

/**
 * One live microphone stream for one control. The toggle turns the microphone on
 * or off, ignores clicks while the browser is still asking for permission, and
 * stops a stream the browser grants after the control has gone.
 */
export function useMicStream(): [MediaStream | null, () => Promise<void>] {
  const [audioStream, setAudioStream] = useState<MediaStream | null>(null);
  const requestPending = useRef(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  useEffect(() => () => stopTracks(audioStream), [audioStream]);

  const toggleMic = useCallback(async () => {
    if (audioStream) {
      stopTracks(audioStream);
      setAudioStream(null);
      return;
    }
    if (requestPending.current) return;
    requestPending.current = true;
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      if (mounted.current) setAudioStream(stream);
      else stopTracks(stream);
    } catch {
      // Mic permission denied
    } finally {
      requestPending.current = false;
    }
  }, [audioStream]);

  return [audioStream, toggleMic];
}
