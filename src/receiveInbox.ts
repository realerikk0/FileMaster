import type { ReceiveCompleted } from "./types";

export const MAX_RECEIVE_CARDS = 3;
const MAX_RECENT_COMPLETIONS = 128;

export interface ReceiveInbox {
  items: ReceiveCompleted[];
  earlierCount: number;
  recentIds: string[];
  announcement: ReceiveCompleted | null;
}

export const emptyReceiveInbox: ReceiveInbox = {
  items: [],
  earlierCount: 0,
  recentIds: [],
  announcement: null,
};

type ReceiveAction =
  | { type: "received"; completion: ReceiveCompleted }
  | { type: "dismissed"; id: string }
  | { type: "cleared" };

/** Only live completion events enter this inbox; snapshots never create alerts. */
export function receiveInboxReducer(
  state: ReceiveInbox,
  action: ReceiveAction,
): ReceiveInbox {
  if (action.type === "cleared") {
    return { ...state, items: [], earlierCount: 0, announcement: null };
  }
  if (action.type === "dismissed") {
    return {
      ...state,
      items: state.items.filter((item) => item.id !== action.id),
    };
  }
  const completion = action.completion;
  if (state.recentIds.includes(completion.id)) return state;
  const items = [completion, ...state.items];
  return {
    items: items.slice(0, MAX_RECEIVE_CARDS),
    earlierCount:
      state.earlierCount + Math.max(0, items.length - MAX_RECEIVE_CARDS),
    // Deduplicate recent retransmitted events without growing session memory forever.
    recentIds: [completion.id, ...state.recentIds].slice(
      0,
      MAX_RECENT_COMPLETIONS,
    ),
    announcement: completion,
  };
}
