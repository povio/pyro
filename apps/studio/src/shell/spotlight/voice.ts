/**
 * Voice for Cmd K. Uses the browser's speech recognition when it has one. Where it does not
 * (Pyro, the engine Studio ships on), the microphone listens for a moment and then says what is
 * missing. It never makes up a transcript.
 */
import { useCallback, useEffect, useRef, useState } from 'react';

interface Recognition {
  lang: string;
  interimResults: boolean;
  continuous: boolean;
  onresult: ((event: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}
type RecognitionCtor = new () => Recognition;

const recognitionCtor = (): RecognitionCtor | undefined => {
  const w = window as unknown as { SpeechRecognition?: RecognitionCtor; webkitSpeechRecognition?: RecognitionCtor };
  return w.SpeechRecognition ?? w.webkitSpeechRecognition;
};

export const NO_VOICE = "Voice needs the desktop app's on-device speech model. This browser has no speech recognition, so nothing was heard.";
const ERRORS: Record<string, string> = {
  'not-allowed': 'The microphone is blocked for this page. Allow it in the browser, then try again.',
  'service-not-allowed': 'The microphone is blocked for this page. Allow it in the browser, then try again.',
  'no-speech': 'Nothing was heard. Try again.',
  'audio-capture': 'No microphone was found.',
  network: 'Speech recognition could not reach its service.',
};

export interface Voice {
  listening: boolean;
  /** A line to show under the input: why voice did not work. */
  note: string | null;
  toggle: () => void;
  clearNote: () => void;
}

export function useVoice(onText: (text: string) => void): Voice {
  const [listening, setListening] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const rec = useRef<Recognition | null>(null);
  const timer = useRef<number | null>(null);
  const onTextRef = useRef(onText);
  onTextRef.current = onText;

  const stop = useCallback(() => {
    if (timer.current != null) window.clearTimeout(timer.current);
    timer.current = null;
    try {
      rec.current?.abort();
    } catch {
      // Already stopped.
    }
    rec.current = null;
    setListening(false);
  }, []);
  useEffect(() => stop, [stop]);

  const toggle = useCallback(() => {
    if (listening) return stop();
    setNote(null);
    const Ctor = recognitionCtor();
    setListening(true);
    if (!Ctor) {
      // Nothing can hear: listen for a moment so the press is acknowledged, then say why.
      timer.current = window.setTimeout(() => {
        timer.current = null;
        setListening(false);
        setNote(NO_VOICE);
      }, 1100);
      return;
    }
    try {
      const r = new Ctor();
      rec.current = r;
      r.lang = navigator.language || 'en-US';
      r.interimResults = true;
      r.continuous = false;
      r.onresult = (event) => {
        let text = '';
        for (let i = 0; i < event.results.length; i++) text += event.results[i]?.[0]?.transcript ?? '';
        if (text) onTextRef.current(text);
      };
      r.onerror = (event) => {
        if (event.error !== 'aborted') setNote(ERRORS[event.error ?? ''] ?? 'Voice input stopped before anything was heard.');
      };
      r.onend = () => {
        rec.current = null;
        setListening(false);
      };
      r.start();
    } catch {
      rec.current = null;
      setListening(false);
      setNote('Voice input could not start in this browser.');
    }
  }, [listening, stop]);

  return { listening, note, toggle, clearNote: useCallback(() => setNote(null), []) };
}
