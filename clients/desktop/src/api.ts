import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  Format,
  checkPermissions as checkCameraPermissions,
  requestPermissions as requestCameraPermissions,
  scan as scanBarcode,
} from "@tauri-apps/plugin-barcode-scanner";
import {
  isPermissionGranted,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import type {
  ProjectChangedEvent,
  ProjectView,
  ServerSnapshot,
} from "./types";

export interface PairDeviceResponse {
  name: string;
  is_new: boolean;
  url: string;
  addrs: string[];
  qr_svg: string;
}

export interface PairedClientInfo {
  name: string;
  created: string;
}

export function newIdempotencyKey(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID();
  }
  return `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

export interface VoiceCapabilities {
  android_recognizer: boolean;
  macos_dictation: boolean;
  web_speech: boolean;
}

declare global {
  interface Window {
    __estadoVoice?: {
      isAvailable: () => boolean;
      start: (prompt: string) => void;
    };
    __estadoVoiceCallback?: (payload: {
      text?: string;
      error?: string;
    }) => void;
  }
}

export async function getVoiceCapabilities(): Promise<VoiceCapabilities> {
  const win = window as unknown as Record<string, unknown>;
  const web_speech = Boolean(
    win.SpeechRecognition || win.webkitSpeechRecognition
  );
  try {
    const native = await invoke<{
      android_recognizer: boolean;
      macos_dictation: boolean;
    }>("voice_capabilities");
    return {
      android_recognizer:
        native.android_recognizer || Boolean(window.__estadoVoice?.isAvailable()),
      macos_dictation: native.macos_dictation,
      web_speech,
    };
  } catch {
    return {
      android_recognizer: Boolean(window.__estadoVoice?.isAvailable()),
      macos_dictation: false,
      web_speech,
    };
  }
}

export type VoiceCaptureResult =
  | { kind: "text"; text: string }
  | { kind: "native_dictation" }
  | { kind: "cancelled" };

export async function startVoiceInput(
  prompt: string,
  targetInput?: HTMLTextAreaElement | HTMLInputElement | null
): Promise<VoiceCaptureResult> {
  // 1. Android native RecognizerIntent bridge (MainActivity.kt)
  if (window.__estadoVoice?.isAvailable()) {
    return new Promise<VoiceCaptureResult>((resolve, reject) => {
      window.__estadoVoiceCallback = (payload) => {
        delete window.__estadoVoiceCallback;
        if (payload.text) {
          resolve({ kind: "text", text: payload.text });
        } else if (payload.error === "cancelled") {
          resolve({ kind: "cancelled" });
        } else {
          reject(new Error(payload.error || "Voice recognition failed"));
        }
      };
      try {
        window.__estadoVoice!.start(prompt);
      } catch (err) {
        delete window.__estadoVoiceCallback;
        reject(err);
      }
    });
  }

  // 2. macOS native system Dictation (Edit -> Start Dictation on focused input)
  const caps = await getVoiceCapabilities();
  if (caps.macos_dictation) {
    targetInput?.focus();
    await new Promise((r) => setTimeout(r, 40));
    await invoke("start_native_dictation");
    return { kind: "native_dictation" };
  }

  // 3. Standard Web Speech API fallback (Chrome / Edge / Safari with Web Speech)
  const win = window as unknown as Record<string, unknown>;
  const SpeechRec = (win.SpeechRecognition || win.webkitSpeechRecognition) as
    | (new () => {
        lang: string;
        interimResults: boolean;
        maxAlternatives: number;
        onresult: ((ev: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
        onerror: ((ev: { error: string }) => void) | null;
        onend: (() => void) | null;
        start: () => void;
      })
    | undefined;
  if (SpeechRec) {
    return new Promise<VoiceCaptureResult>((resolve, reject) => {
      const rec = new SpeechRec();
      rec.lang = navigator.language || "en-US";
      rec.interimResults = false;
      rec.maxAlternatives = 1;
      let settled = false;
      rec.onresult = (ev) => {
        settled = true;
        const transcript = ev.results?.[0]?.[0]?.transcript?.trim() ?? "";
        if (transcript) resolve({ kind: "text", text: transcript });
        else resolve({ kind: "cancelled" });
      };
      rec.onerror = (ev) => {
        settled = true;
        if (ev.error === "aborted" || ev.error === "no-speech") {
          resolve({ kind: "cancelled" });
        } else {
          reject(new Error(`Speech recognition error: ${ev.error}`));
        }
      };
      rec.onend = () => {
        if (!settled) resolve({ kind: "cancelled" });
      };
      rec.start();
    });
  }

  throw new Error(
    "Voice dictation is not available here — use your OS dictation key or type your reply."
  );
}

export async function isMobile(): Promise<boolean> {
  try {
    return await invoke<boolean>("is_mobile");
  } catch {
    return false;
  }
}

export async function scanPairQr(): Promise<string> {
  let perm = await checkCameraPermissions();
  if (perm !== "granted") {
    perm = await requestCameraPermissions();
  }
  if (perm !== "granted") {
    throw new Error("Camera permission is required to scan a pair QR code.");
  }
  const res = await scanBarcode({
    windowed: false,
    formats: [Format.QRCode],
  });
  const content = res.content?.trim() ?? "";
  if (!content.startsWith("estado://pair?")) {
    throw new Error("Scanned QR code is not an estado://pair URL.");
  }
  return content;
}

export async function listServers(): Promise<ServerSnapshot[]> {
  return invoke<ServerSnapshot[]>("list_servers");
}

export async function refreshAll(): Promise<ServerSnapshot[]> {
  return invoke<ServerSnapshot[]>("refresh_all");
}

export async function getProjectView(
  server: string,
  projectId: string
): Promise<ProjectView> {
  return invoke<ProjectView>("get_project_view", {
    server,
    projectId,
  });
}

export async function replyQuestion(
  server: string,
  projectId: string,
  q: string,
  how: "ask" | "accept" | "reject" | "option",
  n?: number
): Promise<{ ok: boolean; result?: string }> {
  return invoke("reply_question", {
    server,
    projectId,
    q,
    how,
    n: n ?? null,
    idempotencyKey: newIdempotencyKey(),
  });
}

export async function replyQuestionText(
  server: string,
  projectId: string,
  q: string,
  text: string
): Promise<{ ok: boolean; result?: string }> {
  return invoke("reply_question_text", {
    server,
    projectId,
    q,
    text,
    idempotencyKey: newIdempotencyKey(),
  });
}

export async function sendMessage(
  server: string,
  projectId: string,
  text: string,
  target?: string | null,
  to?: string | null,
  idempotencyKey?: string
): Promise<{ ok: boolean; m?: string }> {
  return invoke("send_message", {
    server,
    projectId,
    text,
    target: target ?? null,
    to: to ?? null,
    idempotencyKey: idempotencyKey ?? newIdempotencyKey(),
  });
}

export async function setMaster(
  server: string,
  projectId: string,
  handle: string,
  note?: string | null
): Promise<{ ok: boolean; master?: string }> {
  return invoke("set_master", {
    server,
    projectId,
    handle,
    note: note ?? null,
    idempotencyKey: newIdempotencyKey(),
  });
}

export async function setTaskPriority(
  server: string,
  projectId: string,
  taskId: string,
  priority: number
): Promise<{ ok: boolean; id?: string; priority?: number }> {
  return invoke("set_task_priority", {
    server,
    projectId,
    taskId,
    priority,
    idempotencyKey: newIdempotencyKey(),
  });
}

export async function renameProject(
  server: string,
  projectId: string,
  name: string
): Promise<ServerSnapshot[]> {
  return invoke<ServerSnapshot[]>("rename_project", {
    server,
    projectId,
    name,
    idempotencyKey: newIdempotencyKey(),
  });
}

export async function forgetProject(
  server: string,
  projectId: string
): Promise<ServerSnapshot[]> {
  return invoke<ServerSnapshot[]>("forget_project", { server, projectId });
}

export async function addServer(
  pairUrl: string,
  customName?: string
): Promise<ServerSnapshot> {
  return invoke<ServerSnapshot>("add_server", {
    pairUrl,
    customName: customName?.trim() || null,
  });
}

export async function removeRemoteServer(
  name: string
): Promise<ServerSnapshot[]> {
  return invoke<ServerSnapshot[]>("remove_remote_server", { name });
}

export async function pairLocalDevice(
  deviceName: string,
  customAddr?: string
): Promise<PairDeviceResponse> {
  return invoke<PairDeviceResponse>("pair_local_device", {
    deviceName,
    customAddr: customAddr?.trim() || null,
  });
}

export async function listLocalPairedClients(): Promise<PairedClientInfo[]> {
  return invoke<PairedClientInfo[]>("list_local_paired_clients");
}

export async function revokeLocalClient(
  deviceName: string
): Promise<PairedClientInfo[]> {
  return invoke<PairedClientInfo[]>("revoke_local_client", { deviceName });
}

export function onServerUpdate(
  cb: (snap: ServerSnapshot) => void
): Promise<UnlistenFn> {
  return listen<ServerSnapshot>("estado://server-update", (e) => cb(e.payload));
}

export function onProjectChanged(
  cb: (ev: ProjectChangedEvent) => void
): Promise<UnlistenFn> {
  return listen<ProjectChangedEvent>("estado://project-changed", (e) =>
    cb(e.payload)
  );
}

export function onTrayRefresh(cb: () => void): Promise<UnlistenFn> {
  return listen<void>("estado://tray-refresh", () => cb());
}

export async function notifyUrgentQuestion(
  projectName: string,
  qId: string,
  priority: number,
  text: string
): Promise<void> {
  try {
    let granted = await isPermissionGranted();
    if (!granted) {
      const perm = await requestPermission();
      granted = perm === "granted";
    }
    if (granted) {
      sendNotification({
        title: `estado · ${projectName} (P${priority} ${qId})`,
        body: text,
      });
    }
  } catch {
    // Ignore when running outside the native Tauri shell (e.g. browser preview).
  }
}
