// What a message's replies are called (`#624 voice-page-modularity`, moved from the legacy script into
// present/rows; `#228 reply-visible`): their count, and the name of the circle that gathers them
// (`#2618 vibe-talk-reply-dot-gathers`, replacing the `#228` jump-to-one rule).

/** "1 reply", "3 replies". */
const countOf = (n: number): string => `${n} ${n === 1 ? "reply" : "replies"}`;

/** The circle's accessible name: what a tap gathers, or, while gathered, that it puts them back. No channel data. */
const replyMarkerName = (of: number, gathered: boolean): string =>
  gathered ? "Show replies in time order"
    : of === 1 ? "Gather the reply to this message under it" : `Gather its ${of} replies under it`;

export { countOf, replyMarkerName };
