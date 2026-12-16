import { useEffect, useRef, useState } from "react";
import { Mic, Square } from "lucide-react";

interface SpeechRecognitionAlternativeLike {
  transcript: string;
}

interface SpeechRecognitionResultLike {
  readonly isFinal: boolean;
  readonly length: number;
  [index: number]: SpeechRecognitionAlternativeLike;
}

interface SpeechRecognitionEventLike {
  readonly resultIndex: number;
  readonly results: {
    readonly length: number;
    [index: number]: SpeechRecognitionResultLike;
  };
}

interface SpeechRecognitionLike {
  continuous: boolean;
  interimResults: boolean;
  lang: string;
  onstart: (() => void) | null;
  onend: (() => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

function getSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === "undefined") return null;
  const w = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  };
  return w.SpeechRecognition ?? w.webkitSpeechRecognition ?? null;
}

export function isVoiceInputSupported(): boolean {
  return getSpeechRecognitionCtor() !== null;
}

export interface VoiceMicButtonProps {
  /** Called whenever a finalized spoken phrase is transcribed. */
  onTranscript: (text: string) => void;
  disabled?: boolean;
  compact?: boolean;
  title?: string;
  className?: string;
}

/**
 * Web Speech API (`SpeechRecognition` / `webkitSpeechRecognition`) dictation button.
 * Hides gracefully when the runtime/browser does not expose SpeechRecognition.
 */
export function VoiceMicButton({
  onTranscript,
  disabled = false,
  compact = false,
  title = "Dictate reply with microphone",
  className = "",
}: VoiceMicButtonProps) {
  const [supported] = useState<boolean>(() => isVoiceInputSupported());
  const [recording, setRecording] = useState(false);
  const [interim, setInterim] = useState("");
  const recognitionRef = useRef<SpeechRecognitionLike | null>(null);
  const onTranscriptRef = useRef(onTranscript);

  useEffect(() => {
    onTranscriptRef.current = onTranscript;
  }, [onTranscript]);

  useEffect(() => {
    return () => {
      try {
        recognitionRef.current?.abort();
      } catch {
        // ignore cleanup errors
      }
      recognitionRef.current = null;
    };
  }, []);

  if (!supported) return null;

  const stopRecording = () => {
    try {
      recognitionRef.current?.stop();
    } catch {
      // ignore stop errors
    }
    setRecording(false);
    setInterim("");
  };

  const startRecording = () => {
    const Ctor = getSpeechRecognitionCtor();
    if (!Ctor) return;
    try {
      recognitionRef.current?.abort();
    } catch {
      // ignore
    }

    const recognition = new Ctor();
    recognition.continuous = false;
    recognition.interimResults = true;
    recognition.lang =
      (typeof navigator !== "undefined" && navigator.language) || "en-US";

    recognition.onstart = () => {
      setRecording(true);
      setInterim("");
    };

    recognition.onresult = (event) => {
      let finalChunk = "";
      let interimChunk = "";
      for (let i = event.resultIndex; i < event.results.length; i += 1) {
        const res = event.results[i];
        const transcript = res?.[0]?.transcript ?? "";
        if (!transcript) continue;
        if (res.isFinal) {
          finalChunk += transcript;
        } else {
          interimChunk += transcript;
        }
      }
      setInterim(interimChunk.trim());
      const cleaned = finalChunk.trim();
      if (cleaned) {
        onTranscriptRef.current(cleaned);
      }
    };

    recognition.onerror = () => {
      setRecording(false);
      setInterim("");
    };

    recognition.onend = () => {
      setRecording(false);
      setInterim("");
      if (recognitionRef.current === recognition) {
        recognitionRef.current = null;
      }
    };

    recognitionRef.current = recognition;
    try {
      recognition.start();
    } catch {
      setRecording(false);
      setInterim("");
      recognitionRef.current = null;
    }
  };

  const toggle = () => {
    if (disabled) return;
    if (recording) {
      stopRecording();
    } else {
      startRecording();
    }
  };

  return (
    <button
      type="button"
      disabled={disabled}
      onClick={toggle}
      aria-pressed={recording}
      aria-label={recording ? "Stop voice dictation" : title}
      title={
        recording
          ? interim
            ? `Listening: "${interim}" (click to stop)`
            : "Listening... click to stop"
          : title
      }
      className={`relative inline-flex shrink-0 items-center justify-center gap-1 rounded-md border transition disabled:opacity-40 ${
        compact ? "px-2 py-1.5 text-[11px]" : "px-2.5 py-2 text-xs"
      } ${
        recording
          ? "border-rose-500/60 bg-rose-500/20 text-rose-200 hover:bg-rose-500/30"
          : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:border-zinc-700 hover:text-zinc-100"
      } ${className}`.trim()}
    >
      {recording ? (
        <>
          <span className="h-2 w-2 animate-pulse rounded-full bg-rose-400" />
          <Square className="h-3 w-3 fill-current" />
        </>
      ) : (
        <Mic className="h-3.5 w-3.5" />
      )}
    </button>
  );
}
