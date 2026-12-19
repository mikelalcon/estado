import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  buildAppRoute,
  parseAppRoute,
  resolveTargetProjectId,
} from "./router.ts";

describe("SPA URL router (parseAppRoute / buildAppRoute)", () => {
  it("parses project, tab, room, and thread URLs cleanly", () => {
    assert.deepEqual(parseAppRoute("/projects/estado"), {
      projectSlug: "estado",
      tab: "board",
      roomSlug: null,
      threadId: null,
    });
    assert.deepEqual(parseAppRoute("/projects/estado/needs-you"), {
      projectSlug: "estado",
      tab: "inbox",
      roomSlug: null,
      threadId: null,
    });
    assert.deepEqual(parseAppRoute("/project/voxel/overview"), {
      projectSlug: "voxel",
      tab: "overview",
      roomSlug: null,
      threadId: null,
    });
    assert.deepEqual(
      parseAppRoute("/projects/estado/rooms/general/thr_01ABC"),
      {
        projectSlug: "estado",
        tab: "rooms",
        roomSlug: "general",
        threadId: "thr_01ABC",
      },
    );
  });

  it("ignores root, /device, and /bootstrap paths", () => {
    assert.equal(parseAppRoute("/"), null);
    assert.equal(parseAppRoute("/device"), null);
    assert.equal(parseAppRoute("/bootstrap"), null);
  });

  it("roundtrips buildAppRoute -> parseAppRoute for all tabs and rooms", () => {
    const url = buildAppRoute({
      projectSlug: "estado",
      tab: "rooms",
      roomSlug: "general",
      threadId: "thr_99",
    });
    assert.equal(url, "/projects/estado/rooms/general/thr_99");
    assert.deepEqual(parseAppRoute(url), {
      projectSlug: "estado",
      tab: "rooms",
      roomSlug: "general",
      threadId: "thr_99",
    });

    const inboxUrl = buildAppRoute({ projectSlug: "voxel", tab: "inbox" });
    assert.equal(inboxUrl, "/projects/voxel/needs-you");
    assert.deepEqual(parseAppRoute(inboxUrl), {
      projectSlug: "voxel",
      tab: "inbox",
      roomSlug: null,
      threadId: null,
    });

    const timelineUrl = buildAppRoute({ projectSlug: "estado", tab: "timeline" });
    assert.equal(timelineUrl, "/projects/estado/timeline");
    assert.deepEqual(parseAppRoute(timelineUrl), {
      projectSlug: "estado",
      tab: "timeline",
      roomSlug: null,
      threadId: null,
    });
    assert.equal(parseAppRoute("/projects/estado/activity")?.tab, "timeline");

    const decisionsUrl = buildAppRoute({
      projectSlug: "estado",
      tab: "decisions",
    });
    assert.equal(decisionsUrl, "/projects/estado/decisions");
    assert.deepEqual(parseAppRoute(decisionsUrl), {
      projectSlug: "estado",
      tab: "decisions",
      roomSlug: null,
      threadId: null,
    });

    const artifactsUrl = buildAppRoute({
      projectSlug: "estado",
      tab: "artifacts",
    });
    assert.equal(artifactsUrl, "/projects/estado/artifacts");
    assert.deepEqual(parseAppRoute(artifactsUrl), {
      projectSlug: "estado",
      tab: "artifacts",
      roomSlug: null,
      threadId: null,
    });
    assert.equal(parseAppRoute("/projects/estado/artifact")?.tab, "artifacts");
  });

  it("preserves URL project slug across overlapping boot refreshes on F5 (#171)", () => {
    const projects = [
      { id: "prj_voxel", slug: "voxel" },
      { id: "prj_estado", slug: "estado" },
    ];
    // First boot refresh with null currentProjectId resolves to URL slug 'estado'
    const first = resolveTargetProjectId({
      projects,
      currentProjectId: null,
      initialRouteSlug: "estado",
    });
    assert.equal(first, "prj_estado");

    // Overlapping second boot refresh (StrictMode / SSE) still resolves to 'estado', NOT 'voxel'
    const second = resolveTargetProjectId({
      projects,
      currentProjectId: null,
      initialRouteSlug: "estado",
    });
    assert.equal(second, "prj_estado");

    // Once the user switches to 'voxel', currentProjectId wins over initialRouteSlug
    const afterSwitch = resolveTargetProjectId({
      projects,
      currentProjectId: "prj_voxel",
      initialRouteSlug: "estado",
    });
    assert.equal(afterSwitch, "prj_voxel");
  });
});
