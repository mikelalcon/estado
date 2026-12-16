import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { buildAppRoute, parseAppRoute } from "./router.ts";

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
  });
});
