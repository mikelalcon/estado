// Target-aware transport factory.
// Vite resolves `@estado/active-transport` at build time:
// - `VITE_TARGET=web` -> `src/transport/webTransport.ts` (zero mobile/tauri code in dist-web!)
// - `VITE_TARGET=mobile` -> `src/transport/mobileTransport.ts`

import { createPlatformTransport } from "@estado/active-transport";
import { DemoTransport } from "./demoTransport";
import type { EstadoTransport } from "./types";

export function createTransport(): EstadoTransport {
  return createPlatformTransport();
}

export function createDemoTransport(base: EstadoTransport): EstadoTransport {
  return new DemoTransport(base.capabilities);
}
