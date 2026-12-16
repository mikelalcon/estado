import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { normalizeServerAddr, parsePairInput } from "./pairUri.ts";

describe("parsePairInput (estado://pair + HTTPS QR pairing)", () => {
  it("parses estado://pair?addr=...&fp=...&name=... with multiple addresses", () => {
    const fp = "a".repeat(64);
    const parsed = parsePairInput(
      `estado://pair?addr=192.168.1.42:7421&addr=100.64.0.9:7421&fp=${fp.toUpperCase()}&name=Studio%20Mac&code=ABC123`,
    );
    assert.deepEqual(parsed, {
      baseUrl: "https://192.168.1.42:7421",
      code: "ABC123",
      tlsSha256: fp,
      addrs: ["https://192.168.1.42:7421", "https://100.64.0.9:7421"],
      name: "Studio Mac",
    });
  });

  it("supports estado://pair in the server URL field combined with a manual pairing code", () => {
    const fp = "b".repeat(64);
    const parsed = parsePairInput(
      "XYZ789",
      `estado://pair?addr=10.0.0.5:7421&fp=${fp}&name=office`,
    );
    assert.deepEqual(parsed, {
      baseUrl: "https://10.0.0.5:7421",
      code: "XYZ789",
      tlsSha256: fp,
      addrs: ["https://10.0.0.5:7421"],
      name: "office",
    });
  });

  it("parses standard https://host/pair?code=... URLs and raw code + fallback base URL", () => {
    assert.deepEqual(
      parsePairInput("https://estado.team.com/pair?code=PAIR99&name=Team"),
      {
        baseUrl: "https://estado.team.com",
        code: "PAIR99",
        tlsSha256: undefined,
        addrs: ["https://estado.team.com"],
        name: "Team",
      },
    );

    assert.deepEqual(
      parsePairInput("RAW123", "http://127.0.0.1:7421/"),
      {
        baseUrl: "http://127.0.0.1:7421",
        code: "RAW123",
        addrs: ["http://127.0.0.1:7421"],
      },
    );
  });

  it("normalizes host:port addresses while preserving explicit schemes", () => {
    assert.equal(normalizeServerAddr("192.168.1.5:7421/", true), "https://192.168.1.5:7421");
    assert.equal(normalizeServerAddr("http://127.0.0.1:7421/", true), "http://127.0.0.1:7421");
    assert.equal(normalizeServerAddr("10.0.0.2:7421", false), "http://10.0.0.2:7421");
  });
});
