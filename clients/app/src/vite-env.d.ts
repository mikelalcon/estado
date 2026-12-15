/// <reference types="vite/client" />

declare const __ESTADO_TARGET__: "web" | "mobile";

declare module "@estado/active-transport" {
  import type { EstadoTransport } from "./transport/types";
  export function createPlatformTransport(): EstadoTransport;
}
