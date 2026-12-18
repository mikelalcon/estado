import type { CalmInboxResponse, InboxItem } from "../types/estado.ts";

/** Inbox split for the Needs You view: @mentions are their own category, not a tier (#147). */
export interface InboxCategories {
  blocking: InboxItem[];
  mentions: InboxItem[];
  readyFyi: InboxItem[];
  background: InboxItem[];
}

export const isMentionItem = (item: InboxItem): boolean => item.kind === "message.mention";

/**
 * Pull every `message.mention` out of its delivery tier into a dedicated `mentions` list
 * (newest first). A mention is a request for your attention, not a question or an update, so
 * it should be neither mixed into Ready & FYI nor shown as a Tier 1 blocker (pre-#145 items).
 */
export function categorizeInbox(inbox: CalmInboxResponse): InboxCategories {
  const notMention = (i: InboxItem) => !isMentionItem(i);
  const mentions = [...inbox.blocking, ...inbox.ready_fyi, ...inbox.background]
    .filter(isMentionItem)
    .sort((a, b) => b.created_at_ms - a.created_at_ms);
  return {
    blocking: inbox.blocking.filter(notMention),
    mentions,
    readyFyi: inbox.ready_fyi.filter(notMention),
    background: inbox.background.filter(notMention),
  };
}
