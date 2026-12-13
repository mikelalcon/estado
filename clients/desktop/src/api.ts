import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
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

export async function sendMessage(
  server: string,
  projectId: string,
  text: string
): Promise<{ ok: boolean; m?: string }> {
  return invoke("send_message", {
    server,
    projectId,
    text,
    idempotencyKey: newIdempotencyKey(),
  });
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
