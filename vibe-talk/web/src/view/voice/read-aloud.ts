// Read-aloud transport and its controls, owned together (`#624 voice-page-modularity`).
import { READER_PLACE_KEY, browserSpeechChunks, chunkStartSilenceMs, createBlockAskLedger, createReaderIntent, createPreparedSpeech, documentBlockGroups, documentGroupsAlign, documentListedBlockForModel, documentModelBlockForListed, documentModelPieceForListed, dueSegment, heardMsAtPace, heardPosition, isGestureReason, isRecoverableReadFailure, joinBytes, readClock, readGroupIndex, readGroupTarget, readPieces, readSectionStarts, readTimelineWeights, readerContentDigest, readerPlaceEdited, readerPlaceFresh, readerPlaceOf, readerVoiceStands, recoveryWait, sentenceAtAudioPosition, sentenceEnds, silenceFrameCount, speechElapsedMs, speechPosition, speechSegments, ticketEnded, ticketTooShortForBlocks, wavLayout } from "../../core/speech/index.ts";
import { READ_NO_SPEECH_MS, cloudFailureText } from "../../present/call/index.ts";
import { spokenSentenceLength } from "../../foundation/index.ts";
import { DEVICE_SETTINGS, DEFAULT_READ_STEER_WIDTH_PX, clampReadSteerWidth, nearestPace, readPace } from "../../core/settings/index.ts";
import { cardRootOf, idsOf, rowMessages, rowSeen, REPLY_LANDING_GAP_PX } from "../../view/channel/index.ts";
import { browserSpeechFailure } from "../../present/notices/index.ts";
import { isNoise, isSystemMessage } from "../../present/rows/index.ts";
import { childByClass } from "../../view/dom/index.ts";
import { createFollowPause, createStartScrollWatch, followBand, followBehavior, followDelta, inFollowBand, inTallPort, SCROLL_KEYS, tallFollowDelta, topAlignDelta } from "./followscroll.ts";
import type { Message } from "../../contract/index.ts";
import { credentialStaleError, refusalBodyOf } from "../../core/api/index.ts";
import type { ApiRequestOptions, CredentialSession } from "../../core/api/index.ts";
import type { DeviceSettings, ReadAudioSource } from "../../core/settings/index.ts";
import type { PreparedBlock, PreparedEntry, ReadReason, ReaderPlaceRecord, SpeechMoment } from "../../core/speech/index.ts";

/**
 * `#2625 vibe-talk-read-aloud-block0-asked-twice`. How many times one prepared ticket may be
 * asked for the same block by the page's own machinery (a held resume, a view-switch carry, a
 * failure retry) without a fresh gesture from the reader. A gesture asks without limit and
 * starts the count over. Beyond this the read skips the block: a vendor is never asked to say
 * the same block over and over by machinery alone.
 */
export const READ_REASK_LIMIT = 3;
import type { Pacing } from "../../core/settings/index.ts";
import type { AudioPort, SpeechSynthesisPort, StoragePort } from "../../ports/index.ts";
import type { ElementById } from "../dom/index.ts";

interface VoiceConfig {
  readonly playback?: string;
  readonly label?: string;
  readonly chain?: readonly string[];
  readonly pacing?: Pacing | null;
}
interface PrepareReply {
  readonly voices?: readonly { name: string }[];
  readonly default?: { readonly name?: string; readonly standing?: string };
  readonly expires_in_seconds?: number;
  readonly prepared?: readonly { message_id: string; url: string; blocks?: readonly PreparedBlock[] }[];
}
type SpeechSegment = ReturnType<typeof speechSegments>[number];
interface Point { x: number; y: number }
/**
 * Where a read starts. `#2266 vibe-talk-doc-reader-navigator-campaign`: for a
 * DOCUMENT read, `block`/`piece` are in the caller's block-model space (the
 * `texts`/`kinds` cut), never the prepared list's; the owner maps them to
 * prepared pieces at the seek (`documentListedBlockForModel`), as reporting
 * maps back (`documentModelBlockForListed`). For a message read there is no
 * model and `block` stays the prepared list's own index.
 */
interface ReadFrom { part: number; block: number | null; piece?: number; offset?: number; recovery?: number; hold?: boolean; chunk?: number; /** `#3505`: the sentence lit in the block being resumed, so a held cue lights it before audio arrives. */ sentence?: number | null; reason?: ReadReason; heardMs?: number; skipHeard?: boolean; /** `#3505`: cue this held read without asking for its audio; Resume is the ask. */ deferAudio?: boolean; /** `#3505`: the digest of the words this read started with, carried through its rebuilds; undefined captures the rows now, as a fresh read does. */ digest?: string | null; /** `#3505`: the selection a device read spoke under, where a restore names it. */ selectedVoice?: string; /** `#3505`: this message is read by the device voice whatever selection stands, because the device is who left the place. */ deviceVoice?: boolean; /** `#3416`: a fresh autoplay advance cued held, so it still lands as an advance. */ advance?: boolean }

/**
 * `#1838 vibe-talk-reader-continues-into-thread`. A read captured before a view switch, so the
 * switch can resume it in the view it opens: the message and its parts, where it had got to at
 * the smallest unit it is read in (the prepared block of a server read, the chunk of a device
 * read), and whether it was held. Null fields resume from the start of the message.
 */
export interface ReaderSnapshot {
  id: string;
  parts: string[];
  part: number;
  block: number | null;
  chunk: number | null;
  paused: boolean;
  /** `#2625`: how much of the block's audio had been heard at the capture, and whether that was all of it. */
  heardMs?: number;
  heardDone?: boolean;
  /** `#3505`: the sentence the voice was in inside `block`, or null where none was lit. */
  sentence?: number | null;
  /** `#3505`: the channel the read belongs to, which travels with it however the page moves. */
  channel?: string;
  /** `#3505`: the exact voice reading it (`readVoiceIdentity`), and the pace `heardMs` was measured at. */
  voice?: string;
  /** `#3505`: the selection the read started under, and the digest of the words it started with. */
  selectedVoice?: string;
  digest?: string | null;
  pace?: number | null;
}
interface Timeline { startsAt: number | null; endsAt: number; finished: boolean; gaps: readonly (readonly [number, number])[]; speechStartsAt?: number | null; speechEndsAt?: number | null; offset?: number; speechOffset?: number; pauses?: readonly (readonly [number, number])[] }
interface ReadPlayer {
  pause(): void;
  play?(): Promise<void>;
  removeAttribute?(name: string): void;
  load?(): void;
  readonly hearsSpeech?: boolean;
  heardSpeech?(): boolean;
  timeline?(): Timeline;
  addEventListener?(type: string, fn: (...details: unknown[]) => void): void;
}
interface TransportPlayer extends ReadPlayer {
  play(): Promise<void>;
  addEventListener(type: string, fn: (...details: unknown[]) => void): void;
}
/**
 * `#1330 doc-read-highlight`. Where a document read has got to, told to the surface that
 * drew the document: the block being read (its place in the read's blocks, as
 * `segment.block` names it) and the drawn element that block is a piece of, where the
 * prepared blocks say so, else the block itself; or null for the block where the read
 * stopped, finished or failed. The one position report `showReadingPosition` already
 * keeps for message rows, handed out for a surface with no row to light.
 */
type DocumentReadingBlock = (block: number | null, element?: number | null) => unknown;

/**
 * `#1039 documents-read-parity`. What a document read is of, kept whole on the read itself: a jump,
 * a restart or a recovery rebuilds the read from `Playing` alone, and a document has no row to look
 * its words up in. `texts` are the blocks as the device voice says them, one a block; `entry` is the
 * prepared ticket a cloud read plays, resolved as the read starts.
 */
interface DocumentPayload {
  key: string;
  title?: string;
  entry: PreparedEntry | null;
  texts: readonly string[];
  /** `#1505`: the block model's kind of each of `texts`, in the same order, where the caller cut one. */
  kinds?: readonly string[];
  /** `#2266`: first model block of each section, in order, where the caller cut sections. */
  sections?: readonly number[];
  /** `#1330 doc-read-highlight`: where this read is, for the surface that drew it. */
  onReadingBlock?: DocumentReadingBlock;
  /**
   * `#2006 vibe-talk-documents-react`: React pressed on this read: its block and words. `#2864
   * vibe-talk-react-keeps-reading`: a string answer is why no reply could open, said in words, with the read
   * left as it was; anything else is a reply opened.
   */
  onReact?: (block: number, text: string) => unknown;
  /**
   * `#3400 document-bookmarks`: the Documents reader owns this read, so its
   * strip offers the bookmark in Auto's slot. Absent where another surface
   * reads through this owner — a Discuss summary (`#1501`) has no document
   * to bookmark, and a dead button would be worse than the one that stood.
   */
  reader?: boolean;
}
/** Fields are filled by the selected transport; guards retain the original read ticket and lifetime rules. */
interface Playing {
  id: string;
  /** `#1039 documents-read-parity`: what is being read; undefined is a message, as before documents. */
  kind?: "message" | "document";
  /** A document read's payload, retained for its jumps, restarts and recoveries. */
  document?: DocumentPayload;
  audio: ReadPlayer;
  urls: string[];
  parts: string[];
  playback?: string;
  players?: TransportPlayer[];
  segments?: SpeechSegment[];
  segment?: number;
  blocks?: (readonly PreparedBlock[] | null)[];
  streamed?: boolean;
  tickets?: ({ url: string; until: SpeechMoment } | null)[];
  paused: boolean;
  stale?: boolean;
  wasHeld?: boolean;
  /** `#2625`: how much of the current part's audio had been heard when the read was held, in milliseconds. */
  heardMs?: number;
  /** `#2625`: whether that was all of the current part's audio. */
  heardDone?: boolean;
  /** `#3505`: the sentence this read was cued at, until its audio can time one itself. */
  sentence?: number | null;
  /** `#3505`: the channel, exact voice and pace this read was asked for under. */
  channel?: string;
  voice?: string;
  selectedVoice?: string;
  /** `#3505`: the words this read started with (`readerDigestOf`), never recomputed from the rows as they move. */
  digest?: string | null;
  pace?: number | null;
  /** `#3505`: cued held with no audio asked for yet; Resume makes the ask (`resumeReading`). */
  cued?: boolean;
  utterance?: SpeechSynthesisUtterance | null;
  speechTimer?: ReturnType<typeof setTimeout> | null;
  chunk?: number;
  pauseTransport?: (() => void) | null;
  resumeTransport?: (() => void) | null;
}
interface DrawnBlock { element: Element; kind: string; piece: number; pieces: number; alone?: boolean }
type Position = [Node, number];
interface Sentence { from: Position; to: Position; length: number }

/** A box on screen, in the viewport's pixels. */
export interface ScreenBox { top: number; bottom: number; left: number; right: number }

/**
 * `#821 voice-page-read-aloud-react`. What a pause held: the message being read, the words heard there (the
 * sentence lit, else the block or its piece being read), and where they stand on the screen.
 */
export interface HeldSentence { readonly id: string; readonly text: string; readonly box: ScreenBox | null }

/** Live page dependencies; constructing the owner performs no I/O or event registration. */
export interface ReadAloudDependencies<Column = unknown> {
  el<K extends string>(id: K): K extends keyof ElementById ? ElementById[K] : HTMLElement;
  /**
   * `#2347 vibe-talk-read-strip-foot-same-frame`: the read's layout showed, hid or changed the strip
   * (`data-read-strip`): the page measures it at once, so the list's foot moves with it in this task.
   */
  readStripChanged?(): void;
  /**
   * `#821 voice-page-read-aloud-react`. React: open a quoted reply to message `id` on `text`, the words a
   * pause held, under `box` where they stood. `#2864 vibe-talk-react-keeps-reading`: null (or nothing) where it
   * opened, else why not, in words; a promise of that where the message had to be brought back first.
   */
  openSentenceReply(id: string, text: string, box: ScreenBox | null): string | null | void | Promise<string | null>;
  /** `#2864`: whether message `id`'s row stands on screen to open a reply on now (absent: assume it does). */
  sentenceRowShown?(id: string): boolean;
  /** `#837 voice-page-jump-to-reading`: the read, or where it is, changed (`readingRowsShown`). */
  readingMoved(): void;
  leftEl(id: string): HTMLElement;
  deviceSettings(): DeviceSettings;
  guardQuietly(fn: () => unknown): () => Promise<unknown>;
  setStatus(text: string): void;
  api(path: string, options?: ApiRequestOptions): Promise<PrepareReply>;
  renderControlBar(): void;
  browserPorts(): {
    readonly audio: AudioPort<typeof AudioContext, HTMLAudioElement>;
    readonly speech: SpeechSynthesisPort<SpeechSynthesis | null, SpeechSynthesisUtterance>;
  };
  /** Fetch at the original call site, using the browser's binary/stream response capability. */
  fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response>;
  readonly browser: Pick<Navigator, "languages" | "language" | "mediaSession"> | undefined;
  audioAvailable(): boolean;
  clearError(): void;
  heldMessage(id: string): Message | null;
  readonly session: { readonly socket: unknown; readonly chat: boolean };
  showError(text: string, options?: { stay?: boolean }): void;
  eachColumn(fn: () => unknown): void;
  renderChannelRows(): void;
  dismissMessages(body: { messages: string[] }): Promise<void>;
  /**
   * `#886 voice-page-autoplay`. A read of `parts` heard to its end, before its messages are archived (which can
   * redraw the list without them): what reads next, or null.
   */
  nextAfterRead?(parts: string[]): ((archived: Promise<unknown>) => boolean | Promise<boolean>) | null;
  /**
   * `#3220 vibe-talk-reverse-autoplay`. A fresh read is starting (not a jump, a retry or a carry),
   * so autoplay takes down any turn still on offer from the sweep before it.
   */
  freshReadStarted?(): void;
  /**
   * `#2721 vibe-talk-autoplay-advance-top-aligned`, through `#2617`'s one target
   * landing: place `row` (holding message `id`) with `place` and arm its stay-put
   * hold. Optional where a host does not wire the landing; the follow then stands.
   */
  landOnTarget?(row: HTMLElement, id: string, place: (row: HTMLElement) => void): boolean;
  /** The head of the visible area over the list, banners included (`floatingClearance`). */
  floatingClearance?(area: HTMLElement): number;
  /** Where `row` starts on screen, its lines above the tile included (`drawnTop`). */
  drawnTop?(row: HTMLElement): number;
  /** Move the list by `delta` through the one scroll owner (`#1251`). */
  nudge?(area: HTMLElement, delta: number): void;
  /**
   * `#2623 vibe-talk-autoplay-back-to-previous-message`. A read of `parts` heard to its end, ending at
   * `at` (its final segment's part and block, or its device chunk): kept on the trail Back walks.
   */
  rememberFinishedRead?(parts: string[], at: { part: number; block: number | null; chunk: number | null; heardMs?: number }): void;
  /** `#2623`. Take the newest finished read off the trail for Back, or null where there is none. */
  takePreviousRead?(): { parts: readonly string[]; at: { part: number; block: number | null; chunk: number | null; heardMs?: number } } | null;
  rememberForwardRead?(parts: string[], at: { part: number; block: number | null; chunk: number | null; heardMs?: number }): void;
  takeForwardRead?(): { parts: readonly string[]; at: { part: number; block: number | null; chunk: number | null; heardMs?: number } } | null;
  /** #3416 reverse-autoplay-unread: in reverse, Back at the top reads the previous unread, held where this read is; false keeps the trail. */
  previousUnreadRead?(parts: string[], hold?: boolean): boolean;
  /**
   * `#2623`. Make the message `parts` stands for reachable and landed on (its folded run opened, the
   * row placed and held through the one target landing): true where a row was landed on. Reading it
   * stays this owner's; the page only places the row.
   */
  landOnPreviousRead?(parts: readonly string[]): boolean;
  /**
   * `#2623` (liaison 1497). An advance has just started: hold the message `parts` stands for in place
   * and visible (archived, not folded away) until the reader moves on, through the one target
   * landing with a stay-where-it-is placement. The page arms and releases the hold; this owner
   * only says the advance happened.
   */
  holdFinishedRead?(parts: readonly string[]): void;
  readonly currentView: string;
  selectedChannelId(): string;
  shownChannelList(): HTMLOListElement;
  readonly threadListShown: boolean;
  sideColumnUp(): boolean;
  sideShowing(): boolean;
  rowOnScreen(row: Element): boolean;
  inColumn<T>(column: Column, fn: () => T): T;
  readonly columns: { readonly side: Column };
  threadForMessageId(id: string): string | null;
  renderControls(): void;
  /**
   * `#1839 vibe-talk-composer-stays-in-view-while-dictating` x `#1838`: whether a composer
   * holds the view (focused, or input within its hold). While it does, the read's follow
   * places nothing: a read resumed across a view switch must not pull the list back to its
   * anchor over the box being typed in. Optional: a page without the guard never holds.
   */
  composerHeld?(): boolean;
  withThreadQuery(path: string, threadId: string | null): string;
  token(): string;
  /**
   * `#3505 reader-exact-resume`. Where the reader's place outlives the page: the device's
   * storage and this window's, as the UI record keeps its own, and the credential's
   * fingerprint the record is scoped to. Absent where a host keeps no place.
   */
  readerPlace?: { device(): StoragePort; window(): StoragePort; identity(): string };
  /** The credential every transport captures (`#3469` review); the speech fetch is one. */
  credential?(): CredentialSession;
}

export function createReadAloud<Column>(deps: ReadAloudDependencies<Column>) {


  // --- reading a message aloud ----------------------------------------------------------------
  //
  // The owner's ask: in the channel view, the Talk control becomes READ. Turn it on and a tap on any
  // message reads its full text through the configured speech provider; when the audio finishes,
  // the message archives itself. Not hands-free — a tap per message — but it turns a backlog of long
  // bot messages into something that can be worked through with a thumb and an ear, with the greyed
  // rows showing exactly how far you have got.
  //
  // WHY THE SERVER MAKES THE VENDOR CALL. Reading aloud costs money and needs an ElevenLabs account
  // key. A key this page could use is a key this page could leak, so the browser asks its OWN server
  // for audio and never learns the credential; see `api::speak`.
  //
  // WHY THE ARCHIVE IS ON `ended` AND NOT ON TAP. "Read it" and "I am done with it" are the same act
  // only if the reading actually happened. Archiving on tap would file away a message whose audio
  // failed to fetch, or that the reader stopped two seconds in — which is the one thing this mode
  // must not do, because the archive is how they know what is left.

  /**
   * How fast a message is read, as a PERCENTAGE, or null for "however the agent speaks".
   *
   * Null is a real value and not zero: the owner set his agent to speak faster than default, and the
   * right behaviour with no preference expressed is to match it rather than to impose 100%. The
   * server borrows the agent's pace when this sends nothing.
   *
   * Its bounds are the voice's own, as the server states them (`pacing`).
   */
  /** `#567 pace-stepper`. What one press of − or +, or one arrow key in the box, moves the pace by. */
  const READ_SPEED_STEP = 10;
  /**
   * How long the pace must rest before a read in progress takes it up again at the new pace: three
   * presses of + restart the sentence or block once, not three times.
   */
  const READ_SPEED_SETTLE_MS = 600;
  /**
   * How many thread groups one preparation asks for at once (`#2066
   * vibe-talk-page-freeze`, the #2059 note's S1): as many as the server fetches
   * thread messages at once for one preparation. One at a time (#375) made a
   * screen of threads a serial round-trip per thread — bursts of about fifty —
   * each now usually a cache answer of a few milliseconds on the server, whose
   * own fetch is bounded besides; all at once would stack the bursts back up.
   */
  const PREPARE_GROUPS_AT_ONCE = 4;
  let readSpeed: number | null = null;
  /**
   * The paces the voice that will read can deliver, as client-config states them for it: null for a
   * voice that cannot be paced at all (`#2053 vibe-talk-pace-has-no-effect`), undefined until the
   * server has said. Pace offers nothing outside it.
   */
  let pacing: Pacing | null | undefined = undefined;
  /** The device voice's own, which stands whichever server voice is configured. */
  let devicePacing: Pacing | undefined = undefined;
  /** Why Pace is greyed, in the popover, the button's title and its aria. */
  const PACE_UNAVAILABLE = "Pace isn't available with this voice";
  const PACE_UNKNOWN = "Pace can be set once the server has answered";
  /** The pace a read is asked for: none of a voice that takes none, whatever was chosen for another. */
  const paceToRead = () => pacing === null ? null : readSpeed;
  /** The same as a multiplier, 1 being normal. */
  const paceOf = () => { const pace = paceToRead(); return pace === null ? null : pace / 100; };

  /** Put the pace on the page and remember it. */
  function applyReadSpeed(value: number | null) {
    const previous = readSpeed;
    const asked = readPace(value);
    // Never one this voice does not have. One chosen for another voice waits, unused, where this one
    // takes none.
    readSpeed = asked !== null && pacing ? nearestPace(pacing, asked) : asked;
    const reading = paceToRead();
    const shown = reading === null ? 100 : reading;
    const why = pacing === null ? PACE_UNAVAILABLE : pacing === undefined ? PACE_UNKNOWN : null;
    deps.el("read-speed-box").value = `${shown}%`;
    // A voice that cannot be paced greys the whole stepper, bounds included:
    // the controls must not move a number nothing will honour (`#2053`).
    deps.el("read-speed-down").disabled = !pacing || shown <= pacing.min;
    deps.el("read-speed-up").disabled = !pacing || nearestPace(pacing, shown + pacing.step) <= shown;
    deps.el("read-speed-box").disabled = !pacing;
    // Faster than the voice speaks itself: the finished audio is sped up, which can be heard. Said in
    // words beside the red number.
    const spedUp = Boolean(pacing) && shown > pacing!.own_max;
    deps.el("read-speed-box").setAttribute("data-sped-up", spedUp ? "true" : "false");
    deps.el("read-speed-label").setAttribute("data-sped-up", spedUp ? "true" : "false");
    deps.el("read-speed-sped-up").hidden = !spedUp;
    deps.el("read-speed-sped-up").textContent = spedUp
      ? `Sped up: this voice itself speaks up to ${pacing!.own_max}%.` : "";
    deps.el("read-speed").title = why ?? "";
    if (why === null) {
      deps.el("read-speed").removeAttribute("aria-label");
      deps.el("read-speed").removeAttribute("aria-disabled");
    } else {
      deps.el("read-speed").setAttribute("aria-label", `Pace. ${why}.`);
      // The BUTTON is muted too, not only the stepper inside its popover: a
      // live-looking tile hid the fact until it was opened. `aria-disabled`,
      // not `disabled` (the bar's standing rule, 18-control-bar.css): the
      // tile stays tappable, because its tap is what opens the reason.
      deps.el("read-speed").setAttribute("aria-disabled", "true");
    }
    // A button disabled under the focus would drop it to the page: it goes to the box instead.
    const focused = document.activeElement;
    if ((focused === deps.el("read-speed-down") && deps.el("read-speed-down").disabled) ||
        (focused === deps.el("read-speed-up") && deps.el("read-speed-up").disabled)) {
      deps.el("read-speed-box").focus();
    }
    deps.el("speed-value").textContent =
      reading === null
        ? readAloudPlayback === "browser" ? "Pace: device default" : "Pace: as the agent speaks"
        : `Pace: ${reading}%`;
    deps.el("read-pace-help").textContent = !pacing
      ? `${why}.`
      : `This voice reads at ${pacing.min}% to ${pacing.max}%. ` + (readAloudPlayback === "browser"
        ? "Unset, a message uses the device voice's normal pace. A change applies at once, from the " +
          "sentence being read."
        : "Unset, a message is read at whatever pace the voice agent is configured with. A change " +
          "applies at once, from the block being read (a message read whole starts again).");
    deps.el("read-speed-box").setAttribute("aria-label", why !== null
      ? `reading pace. ${why}`
      : readAloudPlayback === "browser"
        ? "reading pace, percent of the device voice's normal pace" : "reading pace, percent of the agent's own");
    deps.el("read-speed-label").textContent = reading === null ? "Pace" : `${reading}%`;
    try {
      deps.deviceSettings().keep(DEVICE_SETTINGS.readSpeed, readSpeed);
    } catch (_error) {
      // A browser that refuses storage still reads at the chosen pace for this session.
    }
    // THE PACE IS BAKED INTO A TICKET. It is chosen at mint time so the tap does not have to send it,
    // which means a ticket minted at the old pace would read at the old pace however the slider now
    // looks — the reader moves the control and hears no difference, the most confusing possible
    // outcome. Throwing them away costs one request and nothing at the vendor.
    if (readSpeed !== previous) {
      forgetPreparedSpeech();
      const stands = capture();
      deps.guardQuietly(prepareSpeech)();
      if (stands()) retakeReadAtPace();
    }
  }

  /** The settle timer of `retakeReadAtPace`; null while none is waiting. */
  let readSpeedSettleTimer: ReturnType<typeof setTimeout> | null = null;

  /**
   * `#567 pace-stepper`. The pace changed while a message is being read: once it rests, the read takes
   * the new pace up where it is. The device voice says the sentence being read again at the new rate
   * (its pause and resume, `#554`); the cloud voice reads the block being read again on tickets at the
   * new pace. `#3505 reader-exact-resume`: that block is the one the speaker clock has reached, not
   * the one a timer last announced, and the new audio is entered at the words already heard there
   * (`heardMsAtPace`) rather than at its top — a pace press isn't a replay the reader asked for. A
   * held read waits: its resume uses the pace then, by the same scaling.
   */
  function retakeReadAtPace() {
    if (readSpeedSettleTimer !== null) clearTimeout(readSpeedSettleTimer);
    readSpeedSettleTimer = setTimeout(() => {
      readSpeedSettleTimer = null;
      const playing = nowPlaying;
      if (playing === null || playing.paused) return;
      if (playing.playback === "browser") {
        if (typeof playing.pauseTransport === "function" && typeof playing.resumeTransport === "function") {
          playing.pauseTransport();
          // A beat between the cancel and the next speak: some engines drop a speak issued in the
          // same moment as a cancel.
          const ticket = readingTicket;
          setTimeout(() => {
            if (ticket === readingTicket && nowPlaying === playing && !playing.paused) playing.resumeTransport!();
          }, 50);
        }
        return;
      }
      if (playing.streamed === true && Array.isArray(playing.segments!)) {
        syncDueSegment(playing);
        const heldAt = heardInSegment(playing);
        const at = playing.segment || 0;
        if (heldAt.done && at + 1 < playing.segments!.length) jumpReading(at + 1);
        else jumpReading(at, "jump", heardMsAtPace(heldAt.heardMs, playing.pace ?? null, paceToRead()));
      }
    }, READ_SPEED_SETTLE_MS);
  }

  /** `#567 pace-stepper`. One press of − (`-1`) or + (`+1`): to the next step of ten, within the range. */
  function stepReadSpeed(direction: number) {
    if (!pacing) return;
    const from = readSpeed === null ? 100 : readSpeed;
    const next = nearestPace(pacing, direction > 0
      ? Math.floor(from / READ_SPEED_STEP) * READ_SPEED_STEP + READ_SPEED_STEP
      : Math.ceil(from / READ_SPEED_STEP) * READ_SPEED_STEP - READ_SPEED_STEP);
    // A voice with coarser paces than a press moves by: to the one beside it, never nowhere.
    applyReadSpeed((next - from) * direction > 0 ? next : nearestPace(pacing, from + direction * pacing.step));
  }

  /**
   * `#567 pace-stepper`. What is typed in the box, taken on Enter or when the box is left: a number,
   * with or without "%", clamped to the range. Anything else puts the pace it had back in the box.
   */
  function commitReadSpeedBox() {
    const value = deps.el("read-speed-box").value.trim();
    // Left as it was shown — tapped into and out of — chooses nothing: an unset pace stays the voice's
    // own, which the box shows as 100%, and a read in progress is not restarted.
    if (value === `${readSpeed === null ? 100 : readSpeed}%`) return;
    const typed = /^(\d{1,4}(?:\.\d+)?)\s*%?$/u.exec(value);
    applyReadSpeed(typed ? Number(typed[1]!) : readSpeed);
  }

  /** What was stored, clamped. Absent means "as the agent speaks", which is not the same as 100%. */
  function storedReadSpeed() {
    return deps.deviceSettings().get(DEVICE_SETTINGS.readSpeed);
  }


  /** Is a tap on a message a request to hear it? Session-only, and only in the channel view. */
  let readingMode = false;
  /**
   * `#3505 reader-exact-resume`. The read a tap asked for, as a snapshot, while its audio is
   * still on its way: its parts and where it's headed, which `pendingRead` alone can't say.
   * The hold isn't kept here, because the reader may hold or resume the read while it loads;
   * the one intent answers that at the capture.
   */
  let pendingPlace: ReaderSnapshot | null = null;
  /** `#3505`: whether a kept reader is waiting to be cued where its message is drawn again. */
  let readerRestoreDone = false;
  /**
   * `#3505 reader-exact-resume`. The place this page last kept, in memory beside storage: a
   * browser that refuses storage still gives a reader back after a document, Voice or another
   * channel, even though a reload there can't. Storage is what a fresh page judges.
   */
  let keptReaderPlace: ReaderPlaceRecord | null = null;
  /** `#3505`: true only inside `shelveReader`'s own stop, which mustn't erase what it just kept. */
  let keepingReaderPlace = false;
  /**
   * `#3505`: whether a channel reading has landed on this page yet. Until one has, the rows
   * on screen are the device's saved copy, and a place judged against them would cue by
   * indexes into words the server may have edited since.
   */
  let readerChannelReadLanded = false;
  /** `#3505`: whether the server has said which voice reads, so a kept place can be judged. */
  let readVoiceKnown = false;
  /** `#3505`: the place last written down, so the sentence tick doesn't rewrite an unchanged one. */
  let readerPlaceWritten = "";
  let readerPlaceHeard = 0;

  // Playback is a capability declared by the backend. Older servers use the audio route. A device
  // voice is explicitly selected; it never falls back to a remote speech service.
  let readAloudPlayback = "audio";
  let readAloudLabel = "Voice provider";
  const READ_AUDIO_SOURCE_KEY = DEVICE_SETTINGS.readAudioSource.key;
  let agentReadAloud: VoiceConfig | null = null;
  let readAudioSource: ReadAudioSource = "device";
  let browserVoicesListening = false;
  let waitingForBrowserVoice = false;
  let browserVoiceProblem = "";

  function storedReadAudioSource() {
    // A browser refusing storage reads as no choice (`DEVICE_SETTINGS.readAudioSource.refused`).
    return deps.deviceSettings().get(DEVICE_SETTINGS.readAudioSource);
  }

  // `#552 wit-tts-provider`. When the server's read-aloud backend is Wit.ai,
  // Settings offers its catalogue: a voice the reader picks here rides on
  // every speech preparation, and the server's configured voice is the
  // fallback the empty choice names.
  const WIT_VOICE_KEY = DEVICE_SETTINGS.witVoice.key;
  let witReadAloud: VoiceConfig | null = null;
  // Only a name in the current catalogue may ride on a speech request. A preference
  // saved on another device or before a catalogue change can be unavailable here.
  let witVoice = "";
  let catalogue: Promise<void> | null = null;
  let catalogueVersion = 0;
  const capture = (): (() => boolean) => {
    const session = deps.credential?.();
    if (!session) return () => true;
    const held = session.capture();
    return () => Boolean(held && session.stands(held));
  };
  let preparedGeneration = 0;
  const witNames = new Set<string>();
  // `#693 voice-settings-validation`: what the server said about its own configured voice, the one
  // the empty choice stands for: "listed", "missing", "unset", or "" when it could not tell.
  let configuredStanding = "";

  // `#563 read-aloud-fallback-chain`. True when the server's configured
  // chain ends with the device voice: a server read that fails for good is
  // then read by this device instead of stopping.
  let chainDeviceTail = false;

  /**
   * Read `parts` with the device voice as a chain's last resort, when the
   * chain ends with it. False when it does not apply or the device cannot
   * read either, so the caller keeps its ordinary failure.
   *
   * @param {Array<string>} parts
   * @param {string} id
   * @param {number} ticket
   */
  function readWithDeviceTail(parts: string[], id: string, ticket: number) {
    if (!chainDeviceTail || readAloudPlayback !== "audio") return false;
    try {
      readWithBrowserSpeech(parts, id, ticket);
      deps.setStatus("Reading with the device voice.");
      return true;
    } catch (_error) {
      return false;
    }
  }

  /** `#1039 documents-read-parity`: {@link readWithDeviceTail} for a document, from `block`. */
  function readDocumentWithDeviceTail(payload: DocumentPayload, id: string, ticket: number, block: number | null, piece = 0) {
    if (!chainDeviceTail || readAloudPlayback !== "audio") return false;
    try {
      readWithBrowserSpeech([id], id, ticket, { payload, from: { part: 0, block, piece } });
      deps.setStatus("Reading with the device voice.");
      return true;
    } catch (_error) {
      return false;
    }
  }

  function storedWitVoice() {
    // A browser refusing storage reads as the configured voice (`DEVICE_SETTINGS.witVoice.refused`).
    return deps.deviceSettings().get(DEVICE_SETTINGS.witVoice);
  }

  /** Choose the Wit.ai voice for later reads; the configured voice when cleared. */
  function setWitVoice(name: unknown, announce = true) {
    const selected = String(name || "");
    if (selected && !witNames.has(selected)) {
      useWitVoice("");
      if (witNames.size) sayWitVoices(true);
      // `#3505`: the configured voice stands again, and a place waiting for it cues now.
      tryRestoreReader();
      return;
    }
    useWitVoice(selected);
    if (witNames.size) sayWitVoices(false);
    try {
      deps.deviceSettings().keep(DEVICE_SETTINGS.witVoice, witVoice);
    } catch (_error) {
      // The choice still applies to this page when storage is unavailable.
    }
    if (announce) {
      deps.setStatus(witVoice ? `Wit.ai voice set to ${witVoice}.` : "Wit.ai will use the configured voice.");
    }
    // `#3505 reader-exact-resume`: a read standing plays on in the voice it started in —
    // this choice is for later reads — and a place shelved under another catalogue voice
    // cues the moment that voice stands again, rather than waiting for a reading to land
    // on a quiet channel.
    tryRestoreReader();
  }

  /** Say what the picker holds; `lost` when the saved voice is not in it. */
  function sayWitVoices(lost: boolean) {
    const unusable = configuredStanding === "missing" ? "The server's configured voice is unavailable."
      : configuredStanding === "unset" ? "The server has no configured voice." : "";
    const saved = lost ? "The saved voice is unavailable. " : "";
    deps.el("wit-voice-state").textContent = !witVoice && unusable ? `${saved}${unusable} Choose a voice.`
      : lost ? `${saved}Using the configured voice.`
      : `${witNames.size} Wit.ai voices available.`;
  }

  function useWitVoice(name: string, prepare = true) {
    deps.el("settings-wit-voice").value = name;
    if (witVoice !== name) {
      witVoice = name;
      forgetPreparedSpeech();
      if (prepare && readingMode && readAudioSource === "wit" && !catalogue) {
        void prepareSpeech();
      }
    }
  }

  /** Fill the Wit.ai voice picker from the server's catalogue. */
  function loadWitVoices() {
    witNames.clear();
    useWitVoice("", false);
    const version = ++catalogueVersion;
    catalogue = fetchWitVoices(version).finally(() => {
      if (version === catalogueVersion) {
        catalogue = null;
        // `#3505`: the chosen voice is only known now, so a kept place can be judged at last.
        // It goes first because the restore is what turns reading mode back on, and the
        // catalogue fix below then re-prepares speech that settling had stranded empty.
        tryRestoreReader();
        if (readingMode && readAudioSource === "wit" && preparedSpeech.size() === 0) {
          void prepareSpeech();
        }
      }
    });
    return catalogue;
  }

  async function fetchWitVoices(version: number) {
    const stands = capture();
    if (!stands()) return;
    const provider = witReadAloud;
    if (!provider) return;
    const picker = deps.el("settings-wit-voice");
    picker.disabled = true;
    try {
      const answer = await deps.api("/api/v1/read-aloud/voices");
      if ((version !== catalogueVersion || !stands() || witReadAloud !== provider)) return;
      const voices = Array.isArray(answer && answer.voices) ? answer.voices! : [];
      witNames.clear();
      picker.replaceChildren();
      const configured = document.createElement("option");
      configured.value = "";
      configuredStanding = String(answer && answer.default && answer.default.standing || "");
      // A choice known not to work is shown for what it is and cannot be picked.
      configured.disabled = configuredStanding === "missing" || configuredStanding === "unset";
      configured.textContent = configuredStanding === "missing" ? "Configured voice (unavailable)"
        : configuredStanding === "unset" ? "Choose a voice" : "Configured voice";
      picker.append(configured);
      for (const voice of voices) {
        const name = String(voice && voice.name || "");
        if (!name.trim() || witNames.has(name)) continue;
        witNames.add(name);
        const option = document.createElement("option");
        option.value = name;
        option.textContent = name.replace(/^wit\$/u, "");
        picker.append(option);
      }
      const saved = storedWitVoice();
      useWitVoice(witNames.has(saved) ? saved : "");
      picker.disabled = witNames.size === 0;
      if (witNames.size > 0 || saved) sayWitVoices(Boolean(saved && !witVoice));
      else deps.el("wit-voice-state").textContent = "Wit.ai listed no voices for this app.";
    } catch (_error) {
      if ((version !== catalogueVersion || !stands() || witReadAloud !== provider)) return;
      witNames.clear();
      useWitVoice("");
      deps.el("wit-voice-state").textContent =
        "Wit.ai voices could not be listed. Reading requires a configured voice until the list returns.";
    }
  }

  /**
   * `#3505 reader-exact-resume`. The exact voice a read is (or would be) spoken by: its
   * playback, its source and a chosen catalogue voice, as `speakingRateKey` tells voices
   * apart for the learned rate. Playback alone couldn't: the agent voice and a chosen Wit.ai
   * voice both arrive as audio, and heard milliseconds in one mouth aren't a place in the
   * other. A device tail after a cloud failure names the device, because that's who read.
   */
  function readVoiceIdentity(playback = readAloudPlayback === "browser" ? "browser" : "audio"): string {
    if (playback === "browser") return "browser|device|";
    return `audio|${readAudioSource === "wit" ? "wit" : "agent"}|${readAudioSource === "wit" ? witVoice : ""}`;
  }

  /**
   * `#3505 reader-exact-resume`. The voice the reader has SELECTED, whatever is speaking
   * just now: a device tail, and Read with device voice, both speak under a cloud selection
   * that stays selected, and a temporary playback switch mustn't rename that selection.
   */
  function selectedVoiceIdentity(): string {
    return readAudioSource === "device" ? "browser|device|" : readVoiceIdentity("audio");
  }

  /** `#3505`: the digest of `parts` as the page holds them now — only a read's start, or a place being judged, asks. */
  function readerDigestOf(parts: readonly string[]): string | null {
    return readerContentDigest(parts.map((part) => readableMessage(part)?.content));
  }

  /** Select where message audio is produced. The toggle itself never waits for either provider. */
  function setReadAudioSource(source: unknown, announce = true) {
    // A stored "agent" from another server-audio backend means the Wit.ai
    // voice on this one: the picker is the same choice under its own name.
    readAudioSource = source === "wit" && witReadAloud ? "wit"
      : source === "agent" && witReadAloud ? "wit"
      : (source === "agent" || source === "wit") && agentReadAloud ? "agent" : "device";
    // `#3505 reader-exact-resume`: a message read standing when the source changes is
    // shelved held at its exact place, under the voice that spoke and the selection it
    // spoke under, so toggling back cues it. The ordinary stop here used to erase that
    // place, which made the toggle a way to lose a long message by accident. A document
    // read, and nothing at all, still take the ordinary stop.
    if (!shelveReader()) stopReading();
    forgetPreparedSpeech();
    const serverSpeech = readAudioSource === "wit" ? witReadAloud
      : readAudioSource === "agent" ? agentReadAloud : null;
    // `#2053 vibe-talk-pace-has-no-effect`: the pace lives or dies with the
    // voice that will read. The device voice always takes a rate; a server
    // voice takes what its backend says in client-config, and nothing else.
    pacing = serverSpeech ? serverSpeech.pacing ?? null : devicePacing;
    if (serverSpeech) {
      readAloudPlayback = String(serverSpeech.playback || "audio");
      readAloudLabel = String(serverSpeech["label"] || "Agent voice");
    } else {
      readAloudPlayback = "browser";
      readAloudLabel = "Device voice";
      prepareBrowserSpeech();
    }
    try {
      deps.deviceSettings().keep(DEVICE_SETTINGS.readAudioSource, readAudioSource);
    } catch (_error) {
      // The selection still applies to this page when storage is unavailable.
    }
    const agent = readAudioSource !== "device";
    deps.el("audio-source").setAttribute("aria-checked", agent ? "true" : "false");
    deps.el("audio-source").setAttribute(
      "aria-label", agent ? `Read messages with ${readAloudLabel}` : "Read messages with device audio"
    );
    deps.el("audio-source").title = agent
      ? `${readAloudLabel}. Tap to use device audio.`
      : `Device audio. Tap to use ${agentReadAloud ? agentReadAloud["label"]! : "the configured agent"}.`;
    deps.el("settings-audio-source").value = readAudioSource;
    deps.el("settings-agent-audio").toggleAttribute("hidden", agentReadAloud === null || witReadAloud !== null);
    deps.el("settings-agent-audio").toggleAttribute("disabled", agentReadAloud === null || witReadAloud !== null);
    deps.el("settings-wit-audio").toggleAttribute("hidden", witReadAloud === null);
    deps.el("settings-wit-audio").toggleAttribute("disabled", witReadAloud === null);
    deps.el("wit-voice-picker").toggleAttribute("hidden", witReadAloud === null);
    // `#563 read-aloud-fallback-chain`: the configured order, first first.
    const chainOrder = serverSpeech && Array.isArray(serverSpeech.chain) ? serverSpeech.chain : [];
    deps.el("settings-chain-order").toggleAttribute("hidden", chainOrder.length < 2);
    if (chainOrder.length >= 2) {
      deps.el("settings-chain-order").textContent = `Voice order: ${chainOrder.join(" → ")}`;
    }
    // The icons are <svg>, and `hidden` reflects only on HTMLElement: assigning `.hidden` here would
    // set an expando and leave the phone icon showing in agent mode.
    deps.el("audio-device-icon").toggleAttribute("hidden", agent);
    deps.el("audio-agent-icon").toggleAttribute("hidden", !agent);
    if (readingMode) {
      setReadState("ready");
      deps.guardQuietly(prepareSpeech)();
    }
    deps.renderControlBar();
    const chosen = readSpeed;
    applyReadSpeed(readSpeed);
    const moved = pacing && chosen !== null && readSpeed !== chosen
      ? ` Pace is now ${readSpeed}%: this voice reads at ${pacing.min}% to ${pacing.max}%.` : "";
    if (announce || moved) deps.setStatus(`Messages will use ${readAloudLabel}.${moved}`);
    // `#3505`: a kept place can be judged now, by the voices it names, and it is judged
    // here rather than at the next reading that lands. A toggle away doesn't erase a
    // shelved reader; a toggle back cues it on the press, since a quiet channel might
    // otherwise supply no delta to cue it by.
    readVoiceKnown = true;
    tryRestoreReader();
  }

  /** The device's speech engine, or null where it has none that can list voices, speak and cancel (`browserPorts`). */
  function browserSpeechEngine() {
    return deps.browserPorts().speech.engine();
  }

  function browserSpeechVoice() {
    const engine = browserSpeechEngine();
    if (!engine) return null;
    // Some browser voices send text to a service. Only voices explicitly reported as local qualify;
    // the phone's configured speech engine still determines how it generates audio. An empty list
    // must never select the browser's implicit default.
    const voices = engine.getVoices().filter((voice) => voice.localService === true);
    const languages = [
      ...(Array.isArray(deps.browser!.languages) ? deps.browser!.languages : []),
      deps.browser!.language,
    ].map((language) => String(language || "").replace(/_/gu, "-").toLowerCase())
      .filter((language, index, all) => language && all.indexOf(language) === index);
    const tagged = voices.map((voice) => ({
      voice,
      language: String(voice.lang || "").replace(/_/gu, "-").toLowerCase(),
    }));
    // A browser's `default` flag means the engine's default, not "safe for this text". Android may
    // report a downloaded voice for another language as both local and default; selecting it made
    // English messages sound like corrupt noise or like another language. Refuse that fallback.
    for (const language of languages) {
      const exact = tagged.filter((entry) => entry.language === language);
      if (exact.length > 0) return (exact.find((entry) => entry.voice.default) || exact[0]!).voice;
    }
    for (const language of languages) {
      const base = language.split("-")[0]!;
      const compatible = tagged.filter((entry) => entry.language.split("-")[0]! === base);
      if (compatible.length > 0) {
        return (compatible.find((entry) => entry.voice.default) || compatible[0]!).voice;
      }
    }
    return null;
  }

  function prepareBrowserSpeech() {
    const engine = browserSpeechEngine();
    if (!engine) return;
    // Chrome may expose an empty list at first. Populate it ahead of the tap; do not defer speak()
    // until this event, because a later callback may no longer have the user's audio permission.
    if (!browserVoicesListening && typeof engine.addEventListener === "function") {
      engine.addEventListener("voiceschanged", () => {
        if (readAloudPlayback === "browser" && waitingForBrowserVoice && browserSpeechVoice()) {
          waitingForBrowserVoice = false;
          if (readingMode) {
            if (deps.el("error").textContent === browserVoiceProblem) deps.clearError();
            setReadState("ready");
            deps.setStatus("Device voice is ready. Tap a message to hear it.");
          }
        }
      });
      browserVoicesListening = true;
    }
    browserSpeechVoice();
  }

  function browserSpeechProblem() {
    if (!browserSpeechEngine()) {
      return "This browser does not expose device speech. Open this page in Chrome on Android.";
    }
    if (!browserSpeechVoice()) {
      waitingForBrowserVoice = true;
      browserVoiceProblem = "No installed device voice matches this browser's language. In Android Settings, open " +
        "Text-to-speech output and download a voice for that language, then return here and tap the message again.";
      return browserVoiceProblem;
    }
    return "";
  }

  const BROWSER_SPEECH_START_MS = 10000;
  const BROWSER_SPEECH_FINISH_MS = 60000;

  // --- where a read's message is drawn: `#540 read-aloud-desktop` ----------------------------------
  //
  // The owner, 2026-10-26, on a desk: in the thread list the device voice said the message "wasn't
  // loaded", and a read's sentence was lit nowhere. Every lookup a read made named the left column's
  // lists, `#discord-log` and `#pinned-log`, and the thread list draws its messages in the cards' list
  // (unpacked rows, Main's rows among the cards) and the right column in `#side-log`. So a read finds its
  // message, and lights its rows, in every list a message row is drawn in, by the lists' own ids,
  // whichever column is being worked on.

  /** Every list a message row that can be read aloud is drawn in. */
  const READABLE_LISTS = ["discord-log", "pinned-log", "side-log", "side-pinned-log", "side-cards"];

  /** The rows of list `id`, or none where the page has no such list. */
  function listRows(id: string) {
    const list = deps.leftEl(id);
    return list && list.children ? [...list.children] : [];
  }

  /** The message whose rows `readingRowsShown` last gave, held through a jump's or a recovery's wait. */
  let readingShownId: string | null = null;

  /**
   * `#837 voice-page-jump-to-reading`. The rows the message being read is drawn in, in lists on screen: while it
   * plays or is held, and through a jump's or a recovery's wait for its next block. None otherwise.
   */
  function readingRowsShown(): HTMLElement[] {
    // Through a wait the read is between blocks: nothing plays, and what is asked for may not be asked yet.
    if (nowPlaying !== null) readingShownId = nowPlaying!.id;
    else if (!readJumpPending && !readRecovering) readingShownId = null;
    else if (pendingRead !== null) readingShownId = pendingRead;
    if (readingShownId === null) return [];
    const style = typeof window === "object" && typeof window.getComputedStyle === "function" ? window.getComputedStyle : null;
    // Drawn, and seen: a list laid out but hidden (`visibility`) shows no row to come back to.
    return (readingRowsOf(String(readingShownId)) as HTMLElement[])
      .filter((row) => typeof row.getClientRects === "function" && row.getClientRects().length > 0 &&
        (style === null || style(row).visibility !== "hidden"));
  }

  /**
   * `reader-huge-msg-scroll`. The jump-to-reading chip's landing for a row taller
   * than the port: centring it (`#837`) would land on its middle, so the jump
   * follows the lit sentence by the tall rule instead (its block, then the row's
   * top, where no sentence is lit). The chip stands while a read is held too
   * (`#837`), so the reader's own tap is explicit: a pause or a held composer
   * never stands it down. False where the row fits the port, or the follow could
   * not place it, leaving the chip's centred landing in charge.
   */
  function jumpToReadingTall(row: HTMLElement): boolean {
    const playing = nowPlaying;
    if (!playing || !rowHoldsRead(row, playing.id)) return false;
    let area: HTMLElement | null = null;
    try { area = deps.el("scroll-area"); } catch (_error) { area = null; }
    if (!area || area.clientHeight <= 0) return false;
    const rect = row.getBoundingClientRect();
    if (rect.bottom - rect.top <= area.clientHeight) return false;
    followPause.reset();
    return followReading(litSentenceRange ?? currentReadingBlock(row) ?? row, 0, true, true);
  }

  /**
   * `#3416`: whether message row `row` stands for message `id`, at any place in the row.
   * Autoplay reads only a mixed grouped row's unread parts, so a read can begin at a later
   * part while the row's `data-id` still names the archived first one; keying the landing,
   * the light or the follow on `data-id` alone left every row dark. A card is none.
   */
  function rowHoldsRead(row: Element, id: string): boolean {
    return !row.hasAttribute("data-card") &&
      (row.getAttribute("data-id") === String(id) || idsOf(row).includes(String(id)));
  }

  /** Every message row drawn for message `id`, wherever in its row it stands, in every list. */
  function readingRowsOf(id: string) {
    return READABLE_LISTS.flatMap(listRows).filter((row) => rowHoldsRead(row, id));
  }

  /**
   * `#3416`: the drawn box of message `id` inside `row` where it isn't the row's first
   * message, else null. An advance into a mixed grouped row lands on that box, since the
   * row's own top is the archived half the voice isn't reading.
   */
  function laterPartBox(row: Element, id: string): HTMLElement | null {
    const at = idsOf(row).indexOf(String(id));
    if (at <= 0) return null;
    const body = childByClass(row, "body");
    return body && body.children ? (body.children[at] as HTMLElement | undefined) ?? null : null;
  }

  /**
   * A fresh read of message `id` brought to where it starts (`#1588`, `#2721`): an autoplay
   * advance, and a row taller than the port, top-aligned through the one target landing —
   * on the part being read where a grouped row begins before it (`#3416`) — and any other
   * fresh start followed as it always was. Both voices land here, so a device advance or a
   * held one goes to what the voice will say exactly as a cloud advance does.
   */
  function landReadStart(id: string, advance: boolean): void {
    const row = readingRowsOf(id)[0] as HTMLElement | undefined;
    if (!row) return;
    let area: HTMLElement | null = null;
    try { area = deps.el("scroll-area"); } catch (_error) { area = null; }
    const tallerThanPort = area !== null && tallerThanSeen(row, area);
    let landed = false;
    if (deps.landOnTarget && deps.floatingClearance && deps.drawnTop && deps.nudge) {
      if (area && (advance || tallerThanPort)) {
        const place = (placed: HTMLElement): void => {
          const head = deps.floatingClearance!(area!) + REPLY_LANDING_GAP_PX;
          const part = laterPartBox(placed, id);
          deps.nudge!(area!, topAlignDelta(part ? part.getBoundingClientRect().top : deps.drawnTop!(placed), head));
        };
        landed = deps.landOnTarget(row, id, place);
      }
    }
    // `reader-huge-msg-scroll`: where the landing is not wired or refuses, a huge row
    // still starts at its top by the tall rule, never centred.
    if (!landed) followReading(laterPartBox(row, id) ?? row, 0, tallerThanPort);
  }

  /**
   * The message `id` as the page holds it: from any row drawn for it, a card's first message
   * (`readCardAloud`), or the store, for one no list draws now. Null when none has it.
   */
  function readableMessage(id: string) {
    const wanted = String(id);
    for (const row of READABLE_LISTS.flatMap(listRows)) {
      const held = row.hasAttribute("data-card") ? [cardRootOf(row)] : rowMessages(row);
      const found = held.find((message) => message && String(message.id) === wanted);
      if (found) return found;
    }
    return deps.heldMessage(wanted);
  }

  /**
   * `#540 read-aloud-desktop`. A press on a card in reading mode reads the thread's first message, as a
   * copy of the card copies it (`#296 copy-highlighted-message`): the server speaks messages, and a
   * summary is not one. The card is marked as its rows are (`markReadingCard`).
   */
  function readCardAloud(row: Element, advance = false, hold = false) {
    const root = cardRootOf(row);
    if (!root) {
      deps.setStatus("This thread's first message is not loaded yet; open the thread to read it.");
      return false;
    }
    // `#3416`: a held Back cues the card's root held too, landing as the advance it is.
    deps.guardQuietly(() => readAloud([String(root.id)],
      hold ? { part: 0, block: null, hold: true, advance } : null,
      advance ? "autoplay" : undefined))();
    return true;
  }

  /** Card `row` says whether its first message is being read, or asked for. Written only where it changes. */
  function markReadingCard(row: Element) {
    const root = cardRootOf(row);
    const id = root ? String(root.id) : null;
    const reading = id !== null && nowPlaying !== null && nowPlaying!.id === id ? "true" : "false";
    const pending = id !== null && pendingRead === id ? "true" : "false";
    if (row.getAttribute("data-reading") !== reading) row.setAttribute("data-reading", reading);
    if (row.getAttribute("data-pending") !== pending) row.setAttribute("data-pending", pending);
  }

  /** Every card in the cards' list, marked as `markReadingCard` says. */
  function paintReadingCards() {
    for (const row of listRows("side-cards")) {
      if (row.hasAttribute("data-card")) markReadingCard(row);
    }
  }

  /** Speak the cached prepared row on the tap's own call stack, without a network request or await. */
  function readWithBrowserSpeech(parts: string[], id: string, ticket: number,
      doc: { payload: DocumentPayload; from: ReadFrom | null } | null = null,
      from: ReadFrom | null = null) {
    const problem = browserSpeechProblem();
    if (problem) throw new Error(problem);
    if (deps.session.socket && !deps.session.chat) {
      throw new Error("Hang up the voice call before reading messages with the device voice.");
    }
    // `#1039 documents-read-parity`. A document arrives cut into the blocks it is read in, so it is
    // chunked A BLOCK AT A TIME and steered by segments like a cloud read; a message keeps the
    // joined-text flat chunking it has always had. Either way `flat` is what is said, in order,
    // each chunk naming its segment (a message's all the zeroth, which nothing reads).
    const docPayload = doc ? doc.payload : null;
    let segments: SpeechSegment[] | undefined;
    let listed: readonly PreparedBlock[] | undefined;
    let flat: { segment: number; text: string }[];
    let startAt = 0;
    if (docPayload !== null) {
      // `#2266`: the device voice speaks the model's own texts, one a block,
      // even where a cloud entry rides along (a device tail): segmenting by
      // the server's pieces while speaking `texts[segment.block]` said the
      // wrong words after any split block. The derived list is 1:1 with the
      // model, so its seek below is the model seek itself. What the entry
      // still decides is only which blocks say nothing (`#1039`): a model
      // block is spoken where any piece of its element group is.
      const entryBlocks = docPayload.entry && docPayload.entry.blocks && docPayload.entry.blocks.length > 0
        ? docPayload.entry.blocks : null;
      let spokenOf: boolean[] | null = null;
      if (entryBlocks) {
        const groups = documentBlockGroups(entryBlocks);
        const groupSpoken = groups.map((group) =>
          group.members.some((index) => entryBlocks[index] && entryBlocks[index]!.spoken !== false));
        if (documentGroupsAlign(groups, docPayload.kinds)
            || ((!docPayload.kinds || docPayload.kinds.length === 0) && groups.length === docPayload.texts.length)) {
          spokenOf = groupSpoken;
        } else {
          spokenOf = docPayload.texts.map((_, at) => {
            const groupAt = groups.findIndex((group, ordinal) => (group.element ?? ordinal) === at);
            return groupAt === -1 ? true : groupSpoken[groupAt]!;
          });
        }
      }
      listed = docPayload.texts.map((said, at) => ({
        kind: docPayload.kinds && docPayload.kinds[at] ? docPayload.kinds[at] as string : "paragraph",
        spoken: spokenOf ? spokenOf[at]! : true, chars: said.length, element: at, piece: 0, pieces: 1,
      }));
      segments = speechSegments([{ blocks: listed }]);
      flat = [];
      segments.forEach((segment, at) => {
        const blockText = segment.block === null ? "" : (docPayload.texts[segment.block] ?? "");
        for (const chunkText of browserSpeechChunks(blockText)) flat.push({ segment: at, text: chunkText });
      });
      if (flat.length === 0) throw new Error("This document has no text to read.");
      const wanted = doc!.from && doc!.from.block !== null
        ? documentListedBlockForModel(listed, docPayload.kinds, doc!.from.block, fromPiece(doc!.from, docPayload.texts))
        : null;
      const startSegment = wanted === null || wanted === -1 ? 0
        : Math.max(0, segments.findIndex((segment) => segment.block === null || segment.block >= wanted));
      startAt = flat.findIndex((one) => one.segment >= startSegment);
      if (startAt < 0) startAt = 0;
      // `#2266` step D: an offset seek starts inside its block — the
      // device voice's own chunks of that block, walked to the offset.
      const seekOffset = doc!.from?.offset;
      if (seekOffset !== undefined && seekOffset > 0) {
        let heard = 0;
        while (startAt + 1 < flat.length && flat[startAt]!.segment === startSegment
            && heard + flat[startAt]!.text.length < seekOffset) {
          heard += flat[startAt]!.text.length;
          startAt += 1;
        }
      }
    } else {
      const text = parts.map((part) => {
        const message = readableMessage(part);
        if (!message) throw new Error("That message is no longer loaded. Refresh the channel and tap it again.");
        // The server prepares the same body for every speech path. Device-local synthesis used to be
        // the exception: it read `content` directly, so markdown and long ids were spoken literally
        // even though Agent audio and Read new both used `spoken_content`.
        return String(message.spoken_content || message.content || "");
      }).join("\n\n");
      flat = browserSpeechChunks(text).map((chunkText) => ({ segment: 0, text: chunkText }));
      if (flat.length === 0) throw new Error("This message has no text to read.");
      // `#1838`: a resumed read says the chunk it was on again, and no earlier one.
      if (from !== null && typeof from.chunk === "number" && Number.isFinite(from.chunk)) {
        startAt = Math.max(0, Math.min(flat.length - 1, Math.floor(from.chunk)));
      }
    }
    const engine = browserSpeechEngine()!;
    const voice = browserSpeechVoice()!;
    waitingForBrowserVoice = false;
    deps.clearError();
    // Retain the current utterance as well as its listeners. Some engines otherwise lose events
    // after garbage collection, which would strand the row and its remaining chunks.
    // `audio.pause` is what a STOP reaches it by: cancel, then unpause the engine — an engine left
    // paused by a held read that was stopped would swallow the next read into a paused queue.
    nowPlaying = { id, kind: docPayload !== null ? "document" : "message", playback: "browser",
      audio: { pause: () => { engine.cancel(); if (typeof engine.resume === "function") engine.resume(); } }, urls: [],
      utterance: null, speechTimer: null, parts, chunk: startAt, paused: false, stale: false,
      channel: deps.selectedChannelId(), voice: readVoiceIdentity("browser"), pace: paceToRead(),
      // `#3505`: who spoke and what stood selected are different facts for a device tail,
      // and the digest names the words the chunks above were cut from. A tail starts its
      // own read of the rows as they stand, so it captures here rather than inheriting
      // the cloud read's digest; a restore passes the digest it already judged.
      selectedVoice: from?.selectedVoice ?? selectedVoiceIdentity(),
      digest: docPayload !== null ? null : from?.digest !== undefined ? from.digest : readerDigestOf(parts),
      pauseTransport: null, resumeTransport: null,
      ...(docPayload !== null
        ? { document: docPayload, segments: segments!, segment: flat[startAt]!.segment, blocks: [listed!] }
        : {}) };
    if (pendingDocument === docPayload) pendingDocument = null;
    // `#828 voice-page-read-nav-center`: its strip, React alone, from the first word.
    renderReadSteer();
    // `#1330 doc-read-highlight`: the first block is the surface's to light from the start.
    if (docPayload !== null) showDocumentBlock();
    // `#1039 documents-read-parity`: a document of several blocks holds the media keys, as a cloud
    // read of several does; one of a single block has nowhere for them to steer to.
    if (docPayload !== null && segments!.length > 1) claimMediaSession();
    // `#1800`: a message read in several chunks holds the keeper too, so the silent loop keeps
    // the output (and a Bluetooth sink) alive in the gaps between utterances, where the next
    // chunk's first words were being clipped. One chunk has no gap to bridge.
    else if (docPayload === null && flat.length > 1) claimMediaSession();
    const current = () => ticket === readingTicket && nowPlaying !== null && nowPlaying!.id === id;
    const fail = (error: unknown) => {
      if (!current()) return;
      // `#434 read-aloud-pause`: as for a streamed part, a failure under a hold is the resume's
      // to repair (the held chunk is spoken again), not the end of a read only paused.
      if (nowPlaying!.paused) {
        nowPlaying = { ...nowPlaying!, stale: true };
        return;
      }
      stopReading();
      setReadState("failed");
      const detail = browserSpeechFailure(error);
      deps.setStatus(detail);
      deps.showError(detail);
    };
    const speakPart = (index: number) => {
      if (!current()) return;
      // Where the read is, at chunk granularity: a resume that cannot simply resume the engine
      // speaks this chunk again, and no other (`#434 read-aloud-pause`).
      nowPlaying!.chunk = index;
      // `#3505`: the sentence is the place on this voice, written as it changes.
      saveReaderPlace();
      const saying = flat[index]!;
      // `#1039 documents-read-parity`: a document's block changes under its chunks, as a cloud
      // read's does at its `playing` boundaries: the count and the strip move with it.
      if (docPayload !== null && nowPlaying!.segment !== saying.segment) {
        nowPlaying = { ...nowPlaying!, segment: saying.segment };
        showReadingPosition();
      }
      const utterance = deps.browserPorts().speech.utterance(saying.text);
      utterance.voice = voice;
      utterance.lang = voice.lang;
      utterance.rate = paceOf() ?? 1;
      const isCurrentPart = () => current() && nowPlaying!.utterance === utterance;
      const watch = (delay: number, error: string) => {
        if (nowPlaying!.speechTimer! !== null) clearTimeout(nowPlaying!.speechTimer!);
        nowPlaying!.speechTimer! = setTimeout(() => {
          if (isCurrentPart()) fail(error);
        }, delay);
      };
      utterance.onstart = () => {
        if (!isCurrentPart()) return;
        watch(BROWSER_SPEECH_FINISH_MS, "speech-timeout");
        // The device voice by name: it may be reading one message in place of the cloud voice
        // (`#548 cloud-read-failures`), which stays the voice selected.
        if (pendingRead === id) deps.setStatus("Reading with Device voice.");
        pendingRead = null;
        setReadState("ready");
        // A document read lights no channel row: there is none of it to redraw.
        if (docPayload === null) deps.eachColumn(deps.renderChannelRows);
      };
      utterance.onerror = (event) => { if (isCurrentPart()) fail(event.error); };
      utterance.onend = () => {
        if (!isCurrentPart()) return;
        if (index + 1 < flat.length) {
          speakPart(index + 1);
        } else if (docPayload !== null) {
          // `#1039 documents-read-parity`: a document heard to its end archives nothing and goes
          // on to nothing: it was never in the reader's queue to begin with.
          endReadGoingOn(false);
          setReadState("ready");
        } else {
          // The ending's own capture (`#3469`), before anything is
          // remembered, measured or archived. The device utterance
          // itself still checks only its ticket — its text was local
          // already — but its archive and the advance behind it are
          // the credential's, and a capture that doesn't stand means
          // the forget already stopped this read.
          const stands = capture();
          if (!stands()) return;
          // `#2623`: this read, heard to its end, is kept for Back before anything goes on.
          rememberFinished(parts, nowPlaying ? nowPlaying.segments : undefined, nowPlaying ? nowPlaying.chunk : undefined);
          // `#886 voice-page-autoplay`: what reads next is found before the archive can redraw the list.
          const next = deps.nextAfterRead ? deps.nextAfterRead(parts) : null;
          endReadGoingOn(next !== null);
          setReadState("ready");
          // The stop's redraw can forget too, so the held capture is
          // asked again in front of the archive's fresh one.
          if (!stands()) return;
          goOnAfterRead(next, deps.guardQuietly(() => deps.dismissMessages({ messages: parts }))(), parts, stands);
        }
      };
      nowPlaying!.utterance = utterance;
      watch(BROWSER_SPEECH_START_MS, "start-timeout");
      try {
        engine.speak(utterance);
      } catch (_error) {
        fail("synthesis-failed");
      }
    };
    // `#434 read-aloud-pause`. The device voice's share of the one pause path. `#554
    // read-pause-reply-resume`: it is a STOP AT THE SENTENCE, never the engine's own pause. Chrome on
    // a phone has none: its `pause()` stops the voice and its `resume()` does nothing (in Chromium,
    // the phone build's speech platform), and the stopped utterance is never ended, so the engine goes on
    // counting it as current and a Resume that asked the engine to resume was silence until the
    // watchdog gave the read up. So the utterance is let go first — the cancel is then not read as
    // this part ending — the engine is emptied, and the watchdog stops with it (an hour on pause is
    // not a timeout). The resume says the sentence it was paused in again, from its start, and goes
    // on: the same on every engine, and after anything the reader did in between (a reply dictated
    // through the keyboard's microphone takes the audio, and can silence an engine's queue).
    nowPlaying!.pauseTransport = () => {
      if (nowPlaying!.speechTimer! !== null) clearTimeout(nowPlaying!.speechTimer!);
      nowPlaying!.speechTimer = null;
      nowPlaying!.utterance = null;
      engine.cancel();
      // An engine cancelled while paused can stay paused (see `audio.pause`).
      if (engine.paused === true && typeof engine.resume === "function") engine.resume();
    };
    nowPlaying!.resumeTransport = () => {
      if (nowPlaying!.utterance !== null) {
        nowPlaying!.utterance = null;
        engine.cancel();
      }
      if (engine.paused === true && typeof engine.resume === "function") engine.resume();
      nowPlaying!.stale = false;
      speakPart(nowPlaying!.chunk || 0);
    };
    // `#3416`: an advance lands on what it will say on this voice too, held or playing;
    // the rows are drawn first, since a held read speaks no utterance to draw them by.
    if (docPayload === null && pendingAdvance) {
      deps.eachColumn(deps.renderChannelRows);
      landReadStart(id, true);
    }
    // An engine a stopped held read left paused must not swallow this one (see `audio.pause`).
    if (engine.paused === true && typeof engine.resume === "function") engine.resume();
    if ((docPayload !== null && doc!.from !== null && doc!.from.hold === true) ||
        (docPayload === null && from !== null && from.hold === true) || readerIntent.held()) {
      // `#1039 documents-read-parity`, as a cloud jump's hold (`#434`): cued at its block, saying
      // nothing, until Resume speaks that segment's first chunk (`resumeTransport` above). A
      // message resumed held across a view switch (`#1838`) cues at its chunk the same way.
      pendingRead = null;
      setReadState("ready");
      nowPlaying = { ...nowPlaying!, paused: true, wasHeld: true };
      mediaSessionState("paused");
      // `#3505`: a held cue speaks no utterance to draw its row by, so the row is marked here.
      if (docPayload === null) deps.eachColumn(deps.renderChannelRows);
      saveReaderPlace(true);
    } else {
      speakPart(startAt);
    }
    renderReadTransport();
  }

  /**
   * Where each visible message can be PLAYED from, resolved before the reader taps anything.
   *
   * Message id -> `{url, until}`: a URL that streams that message's audio, and when its ticket may have
   * ended, on two clocks (`speechDeadlineNow`). The server minted these when read-aloud was switched
   * on: it resolved every id on screen against one Discord window, normalised each for speech, and
   * warmed the voice lookup. What a tap then costs is opening this URL.
   *
   * THE URL CARRIES ITS OWN AUTHORITY, which is the only reason any of this works: an `<audio src>`
   * cannot send an `Authorization` header, and without an `<audio src>` the browser will not stream —
   * it has to be handed a complete file. That is the wait being removed.
   *
   * AND THAT AUTHORITY ENDS. `#290 speech-ticket-refresh`: a ticket lives `expires_in_seconds` from when
   * the server minted it, and a URL played after that is a 404 and "that message could not be played".
   * So each entry keeps its own deadline, `until`: when the request that minted it was SENT, plus that
   * lifetime, so the server's work and the answer's journey shorten how long the URL is used and never
   * stretch it past its ticket. On BOTH clocks, and past either is past: the monotonic one cannot be
   * moved back by a clock change, but on a phone it stops while the device sleeps (`performance.now()`
   * does on iOS, and on Android's CLOCK_MONOTONIC), while the server's ticket keeps ageing; the wall
   * clock goes on through sleep. A wall clock set back only loosens its own check, which the monotonic
   * one still holds; one set forward only prepares a row early. Per entry, because rows are
   * prepared at different times — the screen's batch, a tap's own row (`prepareSpeechFor`). An entry
   * past its deadline is read as missing (`preparedEntry`).
   *
   * Empty is not an error. Anything missing falls back to fetching the audio as a blob, which is
   * exactly what this page did before and is still correct, only slower.
   *
   * The owner is web/src/core/speech `createPreparedSpeech` (`#624 voice-page-modularity`), on this page's
   * two clocks.
   *
   * @type {import("../../core/speech/index.ts").PreparedSpeech}
   */
  const preparedSpeech = createPreparedSpeech({ now: () => speechDeadlineNow() });

  /**
   * The prepared entry for message `id` while its ticket may still be good, else null: an entry past
   * its deadline is dropped, and the row is one with nothing prepared, which the screen's preparation
   * asks for again and a tap prepares again once before it reads by the slower route.
   * `#290 speech-ticket-refresh`.
   *
   * @param {string} id
   */
  function preparedEntry(id: string) {
    return preparedSpeech.entry(id);
  }

  /**
   * Resolve everything on screen so a tap does not have to.
   *
   * Called when read-aloud is switched on, and again as rows arrive or scroll into reach. Cheap to
   * repeat: it asks only for rows with nothing prepared, against messages the server has usually
   * just fetched anyway. It spends NOTHING at the vendor — no audio is generated until a tap.
   *
   * A TAP NEVER WAITS FOR THIS. `#191 read-aloud-first-lag`: a tap on a row that has no ticket yet
   * prepares that row on its own (`prepareSpeechFor`) and starts reading it, and this batch carries
   * on behind it.
   *
   * ONE REQUEST AT A TIME, and a tap takes its place. `#375 read-aloud-latency`: the server prepares
   * one thread per request, and this used to send every thread's request at once. On a chat service
   * whose lookups queue behind one upstream slot, ten threads on screen were ten lookups queued
   * behind each other, and the tapped row's own preparation queued behind all ten: the owner's tap
   * waited 46 to 53 seconds and then failed with them. Now the threads go one after another, the
   * rows on screen first, and a tap that needs a preparation cancels the one in flight
   * (`cancelPrepareSpeech`), which starts again once the tap's own request is answered.
   */
  let prepareSpeechInFlight: Promise<void> | null = null;
  /** Cancels the batch in flight; null when none is. */
  let prepareSpeechAbort: AbortController | null = null;

  async function prepareSpeech() {
    if (prepareSpeechInFlight !== null) return prepareSpeechInFlight;
    const abort = typeof AbortController === "function" ? new AbortController() : null;
    const running = prepareSpeechNow(abort ? abort.signal : null);
    prepareSpeechInFlight = running;
    prepareSpeechAbort = abort;
    try {
      return await running;
    } finally {
      if (prepareSpeechInFlight === running) {
        prepareSpeechInFlight = null;
        prepareSpeechAbort = null;
      }
    }
  }

  /**
   * Stop the batch in flight, so the next `prepareSpeech` starts afresh. Its request is closed, which
   * frees the server's lookup for a tap, and nothing it was answered with afterwards is kept.
   */
  function cancelPrepareSpeech() {
    if (prepareSpeechAbort !== null) prepareSpeechAbort.abort();
    prepareSpeechInFlight = null;
    prepareSpeechAbort = null;
  }

  /** @param {AbortSignal | null} signal */
  async function prepareSpeechNow(signal: AbortSignal | null) {
    if (!readingMode || deps.currentView !== "discord") {
      return;
    }
    if (readAloudPlayback === "browser") {
      prepareBrowserSpeech();
      return;
    }
    if (readAloudPlayback !== "audio") return;
    const channel = deps.selectedChannelId();
    if (!channel) {
      return;
    }
    // The rows the reader can see first, then the rest, each in screen order. `#375`.
    const seen: string[] = [];
    const beyond: string[] = [];
    // `#540 read-aloud-desktop`. And the lists the thread list and the right column draw: their rows, and
    // each card's first message, which a press on the card reads.
    // Not the left column's list behind the thread list, which is out of sight there.
    const shown = deps.shownChannelList();
    const lists = [...(deps.threadListShown ? [] : [shown]), ...(deps.sideColumnUp() ? [deps.leftEl("side-cards")] : []),
      ...(deps.sideShowing() ? [deps.leftEl("side-log")] : [])];
    for (const li of lists.flatMap((list) => (list ? [...list.children] : []))) {
      const card = li.hasAttribute("data-card") ? cardRootOf(li) : null;
      // `#196 auto-read-noise`. A placeholder is not prepared: preparing warms a vendor lookup for a
      // message nobody is going to ask to hear. A tap on one still reads it, preparing it then.
      // `#3469`: infrastructure the same way, a system card's root included. Autoplay
      // steps over it, so the background batch would only ever warm a lookup for a
      // row nobody asked about; a tap still prepares its own row (`prepareSpeechFor`,
      // which asks by id and filters nothing), because the owner asked for that message.
      const held = card ? [card] : rowMessages(li);
      let visible = true;
      try {
        // Against the scroller of the column the row is in.
        visible = li.parentNode === shown ? deps.rowOnScreen(li) : deps.inColumn(deps.columns.side, () => deps.rowOnScreen(li));
      } catch (_error) {
        // Nothing laid out to ask: screen order alone.
      }
      (card ? [String(card.id)] : idsOf(li)).forEach((id, index) => {
        if (id && !preparedEntry(id) && !isNoise(held[index]!) && !isSystemMessage(held[index]!) && !seen.includes(id) && !beyond.includes(id)) {
          (visible ? seen : beyond).push(id);
        }
      });
    }
    const ids = [...seen, ...beyond];
    if (ids.length === 0) {
      return;
    }
    try {
      await requestPreparedSpeech(channel, ids, signal);
    } catch (_error) {
      // PREPARING IS AN OPTIMISATION AND FAILS LIKE ONE. The tap still works without it, by the
      // older and slower route, so taking the channel away over this would trade a slow feature for
      // a broken one.
    }
  }

  /**
   * When a prepared batch's tickets may have ended: from `requestedAt`, taken before the request
   * went, on both clocks (`#290 speech-ticket-refresh`). One rule for a channel's tickets and a
   * document's (`#1039 documents-read-parity`): a batch that says no lifetime gives URLs that are
   * never played — none is not forever.
   */
  function preparedUntil(requestedAt: SpeechMoment, batch: PrepareReply) {
    const lifetimeMs = (Number(batch && batch.expires_in_seconds) || 0) * 1000;
    const until = { mono: requestedAt.mono + lifetimeMs, wall: requestedAt.wall + lifetimeMs };
    return until;
  }

  /**
   * Wait for the voice catalogue, answering whether the preparation that
   * waited is still the standing credential's (`#3469` fold).
   *
   * The credential is captured before the wait and asked about after it.
   * Both prepare paths used to capture their generation only once the
   * catalogue landed, so a batch parked here across a forget woke up under
   * the new generation and minted tickets for the old screen's ids quite
   * legitimately — the catalogue fetch swallows its own stale error, so it
   * didn't save the batch either. `preparedGeneration` isn't the thing to
   * capture early, though: the catalogue landing restores the saved voice,
   * and changing the voice forgets prepared speech, so a batch that took
   * that generation first would abort itself every time a saved voice came
   * back. The credential judges whose ids these are without caring what the
   * voice did meanwhile. A session that captures nothing has already stood
   * the work down — a replacement it just noticed, no token, or a refused
   * one — so there's nothing to wait for.
   *
   * Nothing to wait for answers synchronously, which the callers keep: a
   * batch turning Read on has to go out in that same act, since the first
   * message's autoplay cancels the batch for its own row a moment later
   * and would leave the rest of the screen unprepared.
   */
  function catalogueWait(): (() => boolean) | null | Promise<(() => boolean) | null> {
    const stands = capture();
    if (!stands()) return null;
    if (!(readAudioSource === "wit" && catalogue)) return stands;
    return (async () => {
      while (readAudioSource === "wit" && catalogue) await catalogue;
      return stands() ? stands : null;
    })();
  }

  /**
   * Prepare exactly these messages, one request per thread they belong to, and keep their tickets.
   *
   * The requests go up to [`PREPARE_GROUPS_AT_ONCE`] at a time, started in the order their
   * threads first appear in `ids`, and each thread's tickets are kept as soon as they arrive.
   * `#375 read-aloud-latency` had them one after another, because sent all at once they queued
   * behind each other upstream anyway; since the server answers most preparations from its
   * cache in milliseconds and bounds the rest (`#2066`), one at a time is a serial round-trip
   * per thread on screen for no upstream saving. The bound keeps a screenful of threads from
   * stacking up as one burst again.
   *
   * @param {string} channel the channel the ids are in.
   * @param {Array<string>} ids message ids, most wanted first.
   * @param {AbortSignal | null} [signal] stops it between requests, and closes those in flight.
   */
  async function requestPreparedSpeech(channel: string, ids: string[], signal: AbortSignal | null = null) {
    let ours = catalogueWait();
    if (ours instanceof Promise) ours = await ours;
    if (!ours) return;
    const stands = ours;
    if (signal?.aborted) return;
    // A tap, unlike the background batch, has no AbortSignal. A reply
    // to an earlier voice or pace must not repopulate the cleared cache.
    const generation = preparedGeneration;
    const groups = new Map<string | null, string[]>();
    for (const id of ids) {
      const threadId = deps.threadForMessageId(id);
      if (!groups.has(threadId)) groups.set(threadId, []);
      groups.get(threadId)!.push(id);
    }
    const queue = [...groups];
    const askGroup = async ([threadId, messageIds]: readonly [string | null, string[]]): Promise<void> => {
      // Before the request goes: the tickets may be minted the moment it arrives, and counting from
      // the answer would let a URL outlive its ticket by however long the answer took. `#290`.
      const requestedAt = speechDeadlineNow();
      const batch: PrepareReply = await deps.api(
        `/api/v1/channels/${encodeURIComponent(channel)}/speech/prepare`,
        { method: "POST", body: { ids: messageIds, speed: paceOf(),
          ...(readAudioSource === "wit" && witVoice ? { voice: witVoice } : {}),
          ...(threadId ? { thread_id: threadId } : {}) }, ...(signal ? { signal } : {}) }
      );
      // Cancelled while it was answered: its tickets may be for a pace or a screen that has gone.
      if ((signal?.aborted || generation !== preparedGeneration || !stands())) return;
      const until = preparedUntil(requestedAt, batch);
      for (const entry of (batch && batch.prepared) || []) {
        // `#376 read-aloud-blocks`. The blocks the server will read the message as, when it is more
        // than one: `[{kind, spoken}]`, in drawing order.
        const blocks = Array.isArray(entry.blocks) && entry.blocks.length > 1 ? entry.blocks : null;
        preparedSpeech.keep(String(entry.message_id), { url: entry.url, until, blocks });
      }
    };
    const workers: Promise<void>[] = [];
    for (let at = 0; at < Math.min(PREPARE_GROUPS_AT_ONCE, queue.length); at += 1) {
      workers.push((async () => {
        for (;;) {
          if ((signal?.aborted || generation !== preparedGeneration || !stands())) return;
          const next = queue.shift();
          if (!next) return;
          await askGroup(next);
        }
      })());
    }
    await Promise.all(workers);
  }

  /**
   * `#1039 documents-read-parity`. Prepare one document for reading: the channel prepare's twin
   * against the document's own route, answering in the same shape with the document's key as its
   * one prepared id. The ticket's deadline is kept on both clocks from before the request went,
   * as a channel ticket's is (`requestPreparedSpeech`, `#290 speech-ticket-refresh`).
   */
  async function prepareDocumentSpeech(key: string): Promise<PreparedEntry> {
    let ours = catalogueWait();
    if (ours instanceof Promise) ours = await ours;
    // Stale rather than a sentence about settings: the document went with
    // the credential, and nobody should word a failure over that clear.
    if (!ours) throw credentialStaleError();
    const stands = ours;
    const generation = preparedGeneration;
    const requestedAt = speechDeadlineNow();
    const batch = await deps.api(
      `/api/v1/documents/${encodeURIComponent(key)}/speech/prepare`,
      { method: "POST", body: { speed: paceOf(),
        ...(readAudioSource === "wit" && witVoice ? { voice: witVoice } : {}) } }
    );
    if (!stands()) throw credentialStaleError();
    if (generation !== preparedGeneration) throw new Error("The reading settings changed. Try again.");
    const until = preparedUntil(requestedAt, batch);
    const first = batch && batch.prepared ? batch.prepared[0] : null;
    if (!first || typeof first.url !== "string" || first.url.length === 0) {
      throw new Error("that document could not be prepared for reading");
    }
    const blocks = Array.isArray(first.blocks) && first.blocks.length > 1 ? first.blocks : null;
    return { url: first.url, until, blocks };
  }

  /**
   * `#191 read-aloud-first-lag`. Prepare the row the reader just tapped, NOW, and on its own.
   *
   * A tap on a row with no ticket used to join the batch for the whole screen and wait for all of
   * it. On the measured first read that was 1.78 s of a five-second wait, and most of it was a chat
   * fetch for rows nobody had asked to hear yet. This asks for the tapped row's messages and nothing
   * else, so the read starts as soon as they are ready, while the batch finishes behind it.
   *
   * Never throws. A failure leaves the row unprepared, and the tap falls back to the older and
   * slower route, as it does when the batch fails.
   *
   * Unlike the batch, it does not ask whether Read is on or which view is showing. The batch runs
   * on its own, so it must check that someone is reading; this runs only inside a tap that is going
   * to read anyway, for the same channel and messages the slower route (`fetchSpeech`) would fetch
   * without those checks. Skipping them reaches nothing that route does not.
   *
   * @param {Array<string>} ids the tapped row's message ids, oldest first.
   */
  async function prepareSpeechFor(ids: string[]) {
    const channel = deps.selectedChannelId();
    if (!channel || readAloudPlayback !== "audio") return false;
    const missing = ids.map(String).filter((id) => id && !preparedEntry(id));
    if (missing.length === 0) return false;
    // The batch gives way: on the server its lookup would sit ahead of this one. `#375`. The tap
    // starts it again (`readAloud`) once this is answered.
    cancelPrepareSpeech();
    try {
      await requestPreparedSpeech(channel, missing);
      return true;
    } catch (_error) {
      // As for the batch: the slower route still reads it.
      return false;
    }
  }

  // `#376 read-aloud-blocks`. The life a ticket must still have for a read in blocks to start on it
  // (`BLOCK_READ_TICKET_MARGIN_MS`, `ticketTooShortForBlocks`) is web/src/core/speech's.

  /**
   * Forget what was prepared. The pace is baked into a ticket, so changing it invalidates them, and a
   * batch still in flight would bring back tickets at the old pace: it is cancelled.
   */
  function forgetPreparedSpeech() {
    preparedGeneration += 1;
    cancelPrepareSpeech();
    preparedSpeech.clear();
  }

  /** The message being read right now, and the player reading it. Null when nothing is playing. */
  let nowPlaying: Playing | null = null;

  /**
   * ONE VOICE AT A TIME, and the counter is what makes that true.
   *
   * The owner tapped a message twice and heard TWO copies of it read over each other. `readAloud`
   * stops whatever is playing and then AWAITS the audio — so a second tap arriving during that await
   * found nothing playing to stop, and both fetches went on to build a player. `nowPlaying` was
   * overwritten by the second, leaving the first with no reference and nothing able to pause it: two
   * voices, and only one of them stoppable.
   *
   * A boolean "busy" flag would not fix it either, because the act has to remain INTERRUPTIBLE — the
   * whole point of tapping again is to stop. So every attempt takes a ticket, and any attempt whose
   * ticket is stale by the time its audio arrives throws that audio away instead of playing it. The
   * last tap wins, always, and nothing else ever reaches a speaker.
   */
  let readingTicket = 0;

  /** `#487 read-aloud-recovery`. The try at starting a cut-off read again that is waiting, or null. */
  let readRecoveryTimer: ReturnType<typeof setTimeout> | null = null;

  /**
   * `#2056 vibe-talk-reader-retry-and-error-telemetry`. Why each recent stop
   * stopped: `user_stop` (a tap, the Stop control, leaving the view),
   * `superseded` (a new read took the floor), `jump` (an arrow, a timeline
   * tap, a step), `error` (the voice failed the read), `connection_lost`
   * (the audio stream went away and the read is being tried again). Every
   * stop path names its reason through `noteReadStop` before it stops; the
   * log keeps the last few, and non-user failures are reported to the server
   * (`reportSpeechFailure`) so its counters see them too. A deliberate stop
   * and a supersede are the reader's own acts: recorded here, never
   * reported as failures, and never retried.
   */
  const readStopLog: { reason: string; at: number }[] = [];
  let notedStopReason: string | null = null;
  function noteReadStop(reason: string) {
    notedStopReason = reason;
  }
  /** A failure a retry is answering, for its recovered report (`#2056`). */
  let pendingRecoveryReport: { url: string | null; reason: string; block: number | null } | null = null;

  /**
   * The message a tap has ASKED for, before any audio exists.
   *
   * The whole of the responsiveness complaint. A tap starts a fetch to this server, which starts a
   * request to ElevenLabs, which synthesises the entire message; only when that returns did anything
   * on screen change. The reader tapped and watched nothing happen for seconds — which, before the
   * one-voice-at-a-time fix, is exactly why they tapped again.
   *
   * Set SYNCHRONOUSLY, on the tap, and cleared when the audio starts or the attempt dies. Held apart
   * from `nowPlaying` because "about to be read" and "being read" are different facts and must not
   * look the same: one of them the reader can still change their mind about.
   */
  let pendingRead: string | null = null;
  /**
   * The document surface that may be standing while nothing plays
   * (`#3397 frontier-top-row`): a read preparing, a jump whose ended
   * ticket prepares again, or a recovery through its wait. The jump's
   * paint can't carry this — a recovery has none, and a stop clears it
   * early — so without it, a stop or a failure in those waits had
   * nobody to tell, and the navigator and block light stood for as
   * long as the reader looked at them. Cleared when a read takes over
   * or the surface is told.
   */
  let pendingDocument: DocumentPayload | null = null;

  /** Tell one document surface its read is gone, once. */
  function clearDocumentSurface(payload: DocumentPayload) {
    if (pendingDocument === payload) pendingDocument = null;
    // Assembly (`#3397` + `#3400`): a surface told its read is gone isn't
    // standing either, or a failure inside a jump — the one path that
    // reaches here without an ordinary stop clearing it — would leave
    // the bookmark in the strip's slot over nothing.
    if (standingDocument === payload) { standingDocument = null; renderStripSlot(); }
    if (payload.onReadingBlock) payload.onReadingBlock(null);
  }

  /**
   * `#3400 document-bookmarks`. The document read standing, from the moment
   * its payload is made until an ordinary stop ends it — pending, painted
   * through a jump, held through a recovery's wait, or playing. This owner
   * is the only one that knows all four, so the strip's left slot reads it
   * here rather than the reader inferring a read from position reports,
   * which say nothing about a read still preparing and can't tell a
   * surface kept through a wait (`#3397`) from one a failure stranded.
   */
  let standingDocument: DocumentPayload | null = null;

  /**
   * The strip's left slot (`#3400`): Auto for a message read, the bookmark
   * for a document one. Autoplay sweeps unread message rows in a channel
   * pane and a document read never asks it — heard to its end it goes on to
   * nothing on either transport — so in the document view the button could
   * only cycle the channel's mode for later. The bookmark fills the same
   * fixed box, so the strip's width and the navigator's centring don't move
   * with the swap.
   */
  function renderStripSlot() {
    const documentRead = standingDocument !== null && standingDocument.reader === true;
    const bookmark = deps.el("read-bookmark");
    if (bookmark && bookmark.hidden === documentRead) bookmark.hidden = !documentRead;
    const autoplay = deps.el("read-autoplay");
    if (autoplay && autoplay.hidden !== documentRead) autoplay.hidden = documentRead;
  }
  /**
   * `#2721`: the read being started is an autoplay advance (the `autoplay`
   * ReadReason autoplay's read dep threads): its fresh start lands
   * top-aligned, never centred. Set on every `readAloud` entry, consumed at
   * the cloud start; a reader-started read clears it.
   */
  let pendingAdvance = false;

  /**
   * What the Read control is doing, for the reader rather than for the code.
   *
   * `idle` — the mode is off. `ready` — on, nothing in flight. `working` — a read is being fetched.
   * `failed` — the last attempt did not produce audio.
   *
   * There is deliberately no "connected" state. The provider transport is an implementation detail:
   * it may be reused, expire, or reconnect without changing the reader's task. What the reader can
   * actually be told is whether something is in flight now and whether the last one worked, which is
   * what these four say.
   */
  let readState = "idle";

  function setReadState(state: string) {
    readState = state;
    deps.renderControls();
  }

  /** Stop whatever is playing and forget it. Safe to call when nothing is. */
  function stopReading() {
    // `#2056`: record why this stop happened (the reason its path noted,
    // or the reader's own stop where none did), for the page's stop log.
    readStopLog.push({ reason: notedStopReason ?? "user_stop", at: Date.now() });
    if (readStopLog.length > 16) readStopLog.shift();
    notedStopReason = null;
    // Invalidate every read in flight, not only the one that is audible. A fetch that has not come
    // back yet is still going to build a player unless its ticket is stale.
    readingTicket += 1;
    // `#2058`: an ordinary stop takes the optimistic paint with it; a jump's own
    // teardown keeps it, because the paint IS the position the restart is chasing.
    if (!readJumping) jumpPaint = null;
    // `#3505`: an ordinary stop of a standing message read leaves nothing for a reload to
    // restore. A stop with nothing standing — the boot's voice selection, a view change
    // before the config lands — mustn't clear the place the page hasn't judged yet, a jump's
    // own teardown keeps it because the rebuilt read is about to write it again, and
    // `shelveReader`'s stop keeps it because walking away from a read isn't ending it.
    if (!readJumping) {
      if (!keepingReaderPlace && ((nowPlaying !== null && nowPlaying.kind !== "document") ||
          (pendingRead !== null && !String(pendingRead).startsWith("doc:")))) clearReaderPlace();
      pendingPlace = null;
    }
    // `#1872`: an ordinary stop (not a retry's own restart, which jumps) frees every
    // segment's one retry for the next read the reader starts.
    if (!readJumping) segmentRetries.clear();
    // `#3239`: a read left for another was still read, so the trail keeps it
    // where it stood; only a jump's own teardown isn't a leaving.
    if (!readJumping && !leavingForTrail && nowPlaying !== null && nowPlaying.kind !== "document") {
      rememberFinished(nowPlaying.parts, nowPlaying.segments, nowPlaying.chunk, true);
    }
    // `#821 voice-page-read-aloud-react`. Nothing is held once the read is gone.
    heldSentence = null;
    heldAnchor = null;
    composerHeldRead = false;
    if (!readJumping) readerIntent.stop();
    // `#2864`: any stop but a natural end's own, or Autoplay's next read starting, ends React's moment after it.
    if (!readEnding && !readJumping) endReadEndReact(nowPlaying === null);
    const wasPending = pendingRead !== null;
    pendingRead = null;
    // `#3400`: an ordinary stop ends the standing document read and tells
    // its surface so, playing or not. A jump's or recovery's own teardown
    // (`readJumping`) keeps it, because the read is being rebuilt, and a
    // prepare that fails after that comes back here as an ordinary stop —
    // which is what took the light and the navigator off a read that died
    // mid-jump, where the early return below used to leave both standing.
    if (!readJumping && standingDocument !== null) {
      const ended = standingDocument;
      standingDocument = null;
      // Where the pending memory names the same payload, its clear below
      // (or the playing read's own) carries the one null report.
      if ((nowPlaying === null || nowPlaying.document !== ended) && pendingDocument !== ended) {
        ended.onReadingBlock?.(null);
      }
    }
    // `#487 read-aloud-recovery`. A read waiting to start again after it was cut off held the media
    // keys and the audio output through the wait, as a jump does; stopped now, it gives them back.
    if (readRecoveryTimer !== null && !readJumping) {
      clearTimeout(readRecoveryTimer);
      readRecoveryTimer = null;
      releaseMediaSession();
      quietReadAloudContext();
    }
    if (nowPlaying === null) {
      // `#3397`: nothing playing isn't nothing standing. A stop during
      // a prepare, a jump's reprepare or a recovery wait still owes the
      // document's surface its null, or the strip outlives the read.
      if (!readJumping && pendingDocument !== null) clearDocumentSurface(pendingDocument);
      // ABORTING A READ THAT NEVER STARTED still has to take the highlight off. This returned early,
      // so a message aborted while its audio was still being fetched stayed lit with nothing coming
      // — the row claimed to be working on something that had already been abandoned.
      if (wasPending) {
        if (readingMode) {
          setReadState("ready");
        } else {
          // `#451 read-strip-followups`: out of the mode nothing else redraws the transport, whose
          // Read said Stop for the fetch just cancelled.
          renderReadTransport();
        }
        deps.eachColumn(deps.renderChannelRows);
      }
      // `#3400`: the strip and its slot settle even where nothing played.
      renderReadSteer();
      renderReadTransport();
      return;
    }
    const { audio, urls, speechTimer, players } = nowPlaying;
    const stoppedDocument = nowPlaying.kind === "document" ? nowPlaying.document : undefined;
    nowPlaying = null;
    // `#1330 doc-read-highlight`: a stopped document read's surface takes its light off.
    // A jump hasn't stopped, though (`#3397 frontier-top-row`): its
    // optimistic paint already said where the read is going, and a null
    // here made the reader forget its whole navigator on every Next —
    // the built rows, a deliberate place in them, and a render a
    // standing pointer was holding back. What clears the surface when
    // the rebuild never arrives is `pendingDocument`, above, and a
    // failure tells its own payload where it happens.
    if (!readJumping && stoppedDocument) clearDocumentSurface(stoppedDocument);
    // `#376 read-aloud-blocks`. The media keys and the steering strip belong to a read in progress,
    // and a jump to another block of it is still that read.
    if (!readJumping) releaseMediaSession();
    renderReadSteer();
    // `#434 read-aloud-pause`: with nothing playing, Pause/Resume give the Read button back.
    renderReadTransport();
    clearReadingSentence();
    if (speechTimer !== null && speechTimer !== undefined) clearTimeout(speechTimer);
    for (const player of players || [audio]) {
      try {
        player.pause();
        // A paused `<audio>` keeps downloading. Dropping its source closes a streamed response,
        // which is what tells the server to interrupt the agent instead of generating on for
        // nobody.
        if (typeof player.removeAttribute === "function" && typeof player.load === "function") {
          player.removeAttribute("src");
          player.load();
        }
      } catch (_error) {
        // A player that will not pause is not a reason to leave the page in a reading state.
      }
    }
    if (!readJumping) quietReadAloudContext();
    // The object URL holds the audio alive until it is revoked, and this mode fetches one per
    // message: not revoking is a leak that grows with the length of the backlog. ALL of them on a
    // combined row, including the parts that had not been reached — they were all fetched.
    for (const url of urls) {
      if (url && typeof URL !== "undefined" && URL.revokeObjectURL) {
        URL.revokeObjectURL(url);
      }
    }
    if (wasPending && readingMode) setReadState("ready");
    deps.eachColumn(deps.renderChannelRows);
    // `#1505 documents-read-controls-highlight-tap`: a stop is a transport
    // change too — the pane that stood for the read leaves with it, on
    // every stop path (toggle, Back, view switch), not only the ones that
    // pass through `setReadState`.
    deps.renderControls();
  }

  /**
   * `#1838 vibe-talk-reader-continues-into-thread`, made exact by `#3505 reader-exact-resume`.
   * The read in progress, captured for `resumeReader` to take up in the view a switch opens,
   * and written down for a reload to reopen with (`saveReaderPlace`): one snapshot for every
   * crossing, so they can't disagree about where the reader was. The audio clock names the
   * paragraph (`syncDueSegment`), never the segment a timer last announced, and the sentence
   * is the one the light would draw. A message read only: a document read belongs to its own
   * surface and is not carried. A read still on its way keeps its parts, where it's headed and
   * whether the reader had held it. Null when nothing is playing or asked for.
   */
  function readerSnapshot(): ReaderSnapshot | null {
    if (nowPlaying !== null) {
      if (nowPlaying.kind === "document") return null;
      const playing = nowPlaying;
      syncDueSegment(playing);
      const segment = playing.segments && typeof playing.segment === "number"
        ? playing.segments[playing.segment] : undefined;
      const heldAt = heardInSegment(playing);
      const found = segment && playing.playback !== "browser" ? sentenceAt(playing) : null;
      return {
        id: String(playing.id),
        parts: Array.isArray(playing.parts) ? playing.parts.map(String) : [String(playing.id)],
        part: segment ? segment.part : 0,
        block: segment ? segment.block : null,
        chunk: typeof playing.chunk === "number" ? playing.chunk : null,
        paused: playing.paused === true,
        // The timeline's own answer, with a cue's kept place as its fallback
        // (`heardInSegment`): a pause's fields from an earlier paragraph can't outvote it.
        heardMs: heldAt.heardMs,
        heardDone: heldAt.done,
        sentence: found === null ? (playing.sentence ?? null) : found.index,
        channel: playing.channel || deps.selectedChannelId(),
        voice: playing.voice || readVoiceIdentity(playing.playback === "browser" ? "browser" : "audio"),
        selectedVoice: playing.selectedVoice,
        digest: playing.digest,
        pace: playing.pace !== undefined ? playing.pace : paceToRead(),
      };
    }
    if (pendingRead !== null && !String(pendingRead).startsWith("doc:")) {
      // `#3505`: the parts and target the tap asked for, and the hold the reader may have
      // taken while the audio was loading, which only the one intent knows.
      const place = pendingPlace !== null && pendingPlace.id === String(pendingRead) ? pendingPlace
        : { id: String(pendingRead), parts: [String(pendingRead)], part: 0, block: null, chunk: null, paused: false };
      return { ...place, paused: place.paused || readingPaused() };
    }
    return null;
  }

  /**
   * `#3505 reader-exact-resume`. Write the reader's place down where a reload can find it:
   * this window's storage and the device's, scoped to the credential and the channel. The
   * sentence tick calls this as the voice moves, so an unchanged place isn't rewritten six
   * times a second; a changed paragraph, sentence or hold is, and so is a second of audio.
   * `force` is the page's last moments, where the exact heard time matters.
   */
  function saveReaderPlace(force = false, given: ReaderSnapshot | null = null): void {
    const snapshot = given ?? readerSnapshot();
    if (snapshot === null) return;
    // The read's own channel, never whichever one the page has moved on to: the selection
    // changes before a channel switch shelves the read it leaves, and a tick that asked the
    // page would file that reader under the new channel.
    const channel = snapshot.channel || deps.selectedChannelId();
    if (!channel) return;
    // The voice actually reading and the selection it spoke under, which a device tail
    // after a cloud failure keeps apart: its chunks mean nothing to the cloud voice, and
    // the cloud selection standing again is still what cues those chunks back.
    const voice = snapshot.voice || readVoiceIdentity();
    const selectedVoice = snapshot.selectedVoice ??
      (voice.startsWith("browser|") ? selectedVoiceIdentity() : voice);
    const playback = voice.startsWith("browser|") ? "browser" : "audio";
    const pace = snapshot.pace !== undefined ? snapshot.pace : paceToRead();
    const key = [snapshot.id, snapshot.parts.join(","), snapshot.part, snapshot.block,
      snapshot.chunk, snapshot.sentence ?? null, snapshot.paused, snapshot.heardDone === true,
      readingMode, voice, selectedVoice, snapshot.digest ?? "", pace, channel].join("|");
    if (!force && key === readerPlaceWritten &&
        Math.abs((snapshot.heardMs ?? 0) - readerPlaceHeard) < 1000) return;
    readerPlaceWritten = key;
    readerPlaceHeard = snapshot.heardMs ?? 0;
    const store = deps.readerPlace;
    keptReaderPlace = {
      v: 1, identity: store ? store.identity() : "this-page", channel, playback, voice, selectedVoice, pace,
      // The words the read started with, carried on the snapshot. Recomputing here digested
      // an edit that landed during playback as if the old audio had said it, and the place
      // then resumed by indexes into words nobody heard. Only a snapshot with no digest at
      // all — no read this code started makes one — is captured as the rows stand.
      digest: snapshot.digest !== undefined ? snapshot.digest : readerDigestOf(snapshot.parts),
      readingMode,
      id: snapshot.id, parts: snapshot.parts, part: snapshot.part, block: snapshot.block,
      chunk: snapshot.chunk, sentence: snapshot.sentence ?? null,
      heardMs: snapshot.heardMs ?? 0, heardDone: snapshot.heardDone === true,
      paused: snapshot.paused, at: Date.now(),
    };
    if (!store) return;
    const record = JSON.stringify(keptReaderPlace);
    for (const where of [store.window, store.device]) {
      try { where().setItem(READER_PLACE_KEY, record); } catch (_error) {
        // A browser that refuses storage still reads, and this page still remembers; only a
        // reload there can't reopen where the reader left off.
      }
    }
  }

  /**
   * `#3505 reader-exact-resume`. Walk away from a message read without ending it: its exact
   * place is kept held, its sound stops, and `tryRestoreReader` cues it again wherever its
   * message is drawn next. This is the owner's accident — a document link tapped with partial
   * attention, then Back — and it's the same departure as Voice, another channel, a switch
   * between Main and All, a screen that takes a device read's sound away (Settings, Help,
   * sign-in) and a change of voice source, so they all come here rather than each deciding
   * again. False where
   * no message read stands, which leaves a document read (and nothing at all) to the caller's
   * ordinary stop.
   */
  function shelveReader(): boolean {
    const snapshot = readerSnapshot();
    if (snapshot === null) return false;
    // Held, whatever it was doing: coming back to sound nobody asked for would be its own
    // accident, and one Resume is the whole of what the reader owes it.
    saveReaderPlace(true, { ...snapshot, paused: true });
    readerRestoreDone = false;
    keepingReaderPlace = true;
    try {
      stopReading();
    } finally {
      keepingReaderPlace = false;
    }
    return true;
  }

  /**
   * `#3505`: keep a capture held where the move that took it didn't land
   * where it was going — a layout change the reader walked away from
   * while its thread was still landing, say. The stop that captured it
   * erased the kept place, as a carry's stop does, so without this the
   * capture would be the only copy and dropping it would lose the read.
   */
  function shelveReaderCarry(snapshot: ReaderSnapshot): void {
    saveReaderPlace(true, { ...snapshot, paused: true });
    readerRestoreDone = false;
  }

  /** `#3505`: no read stands to reopen with — the reader stopped it, or heard it to its end. */
  function clearReaderPlace(): void {
    readerPlaceWritten = "";
    readerPlaceHeard = 0;
    keptReaderPlace = null;
    const store = deps.readerPlace;
    if (!store) return;
    for (const where of [store.window, store.device]) {
      try { where().removeItem(READER_PLACE_KEY); } catch (_error) { /* refused storage keeps nothing either */ }
    }
  }

  /**
   * `#1838`. Take a captured read up again in the view now on screen, at the smallest unit it
   * was on — that one unit is said again, and the read then goes on through this view as any
   * read started here would (autoplay included). The voice is the page's own, and `#3505
   * reader-exact-resume` won't drop one voice's heard milliseconds into another's mouth: a
   * capture another voice made isn't taken up, though the capture itself is never thrown
   * away — it waits held for that voice to stand again. A device tail under a cloud
   * selection is the exception `readerVoiceStands` names, and the device voice takes it up
   * by its own chunks. Words that changed or went missing since the read started restart
   * at the message, with the parts that remain. A pace the reader changed while the
   * read was away is theirs to resume at, so what was heard is scaled into it
   * (`heardMsAtPace`) rather than measured again in the faster audio. False, with the read
   * stopped and the reason said on the status line, when this view does not draw the message:
   * a switch that cannot carry the read fails safe, never silently.
   */
  function resumeReader(snapshot: ReaderSnapshot, reason: ReadReason = "view-switch", deferAudio = false): boolean {
    if (snapshot.voice && !readerVoiceStands(snapshot, selectedVoiceIdentity())) {
      // Changing a catalogue voice while a read played used to lose it here outright: the
      // switch had already stopped the read, the stop erased its place, and this refusal
      // saved nothing. Shelved held instead, the exact place cues again the moment the
      // reader chooses that voice back.
      saveReaderPlace(true, { ...snapshot, paused: true });
      readerRestoreDone = false;
      readingMode = false;
      setReadState("idle");
      deps.setStatus("That read was in another voice; its place is kept held.");
      return false;
    }
    const drawn = readingRowsOf(snapshot.id).length > 0 ||
      listRows("discord-log").some((row) => idsOf(row as HTMLElement).includes(snapshot.id));
    if (!drawn) {
      // `#3505`: the sound stops, as it must, and the place waits held for a view that draws
      // the message again — a thread that doesn't hold it isn't a reason to lose the reader.
      saveReaderPlace(true, { ...snapshot, paused: true });
      readerRestoreDone = false;
      readingMode = false;
      setReadState("idle");
      deps.setStatus("Reading stopped: that message is not in this view.");
      return false;
    }
    // `#3505`: the digest names the words the read started with, so an edit during
    // playback, a later part deleted (which digests as null), or a digest nobody could
    // take all restart at the message rather than by stale indexes. The parts that remain
    // are what's read — asking a voice for a deleted message would lose the rest too —
    // and the restarted read captures the words as they stand, or every later departure
    // would judge it edited against the old digest and start it over again.
    let place = snapshot;
    if (snapshot.digest !== undefined && readerPlaceEdited(snapshot.digest, readerDigestOf(snapshot.parts))) {
      const remaining = snapshot.parts.filter((part) => typeof readableMessage(part)?.content === "string");
      place = { ...snapshot,
        parts: remaining[0] === snapshot.id ? remaining : [snapshot.id, ...remaining.filter((part) => part !== snapshot.id)],
        part: 0, block: null, chunk: null, sentence: null, heardMs: 0, heardDone: false,
        digest: undefined };
    }
    deps.guardQuietly(() => readAloud(place.parts, {
      part: place.part, block: place.block,
      ...(place.chunk !== null ? { chunk: place.chunk } : {}),
      sentence: place.sentence ?? null,
      hold: place.paused,
      // `#2625`: carried at the place it had heard to — a block heard whole is skipped, a
      // block part-heard is played from there, not from its top.
      reason,
      heardMs: heardMsAtPace(place.heardMs ?? 0, place.pace !== undefined ? place.pace : null, paceToRead()),
      skipHeard: place.heardDone === true,
      deferAudio,
      digest: place.digest,
      selectedVoice: place.selectedVoice,
      // The device voice left this place, so the device voice takes it up, whatever
      // selection stands over it.
      deviceVoice: place.voice !== undefined && place.voice.startsWith("browser|"),
    }))();
    return true;
  }

  /**
   * `#3505 reader-exact-resume`. Cue a kept reader held at the exact paragraph and sentence it
   * left, once the voice is known, its channel is on screen and the message is drawn. One
   * restore serves every return — Back from a document, Voice left behind, a channel come
   * back to, a reload — because `shelveReader` and the page's last moments keep the same
   * record, and a second cue path would be a second answer. Called as the config lands, as
   * the channel view and the main screen come up, as a voice choice changes and as each
   * reading of a channel lands, an unchanged delta included; it simply waits where
   * any of those isn't true yet, another channel's reader and another voice's included,
   * since either may be what's standing next.
   *
   * Held is what a return can honestly offer, and it's what the owner asked for: "just where
   * I left off except paused". A browser won't let a reopened page make sound before a
   * gesture anyway. The cue asks for no audio either (`deferAudio`): preparing a ticket costs
   * the vendor nothing and names the blocks the strip and the light stand on, while the block
   * itself is bought by Resume, so a reader who never resumes was never charged for. A place
   * older than `READER_PLACE_MAX_AGE_MS` is dropped rather than cued, a damaged record or
   * another credential's settles the question with no reader, and a message edited meanwhile
   * cues at its start, because its old indexes name other words now.
   */
  /** `#3505`: a channel reading has landed, so a kept place may be judged against its rows. */
  function readerRowsLanded(): void {
    readerChannelReadLanded = true;
    tryRestoreReader();
  }

  function tryRestoreReader(): void {
    if (readerRestoreDone || !readVoiceKnown || !readerChannelReadLanded) return;
    if (deps.currentView !== "discord") return;
    // A read standing is the reader's latest move, not a reason to forget the kept one: a
    // Discuss summary read over the channel ends, and the next reading that lands asks again.
    if (nowPlaying !== null || pendingRead !== null || readJumpPending || readRecovering) return;
    // The chosen catalogue voice arrives with the catalogue; judging before it would call
    // every chosen-voice place another voice's.
    if (readAudioSource === "wit" && catalogue !== null) return;
    const store = deps.readerPlace;
    let kept = keptReaderPlace;
    if (kept === null && store) {
      let raw: string | null = null;
      for (const where of [store.window, store.device]) {
        try { raw = where().getItem(READER_PLACE_KEY); } catch (_error) { raw = null; }
        if (raw !== null) break;
      }
      kept = readerPlaceOf(raw);
    }
    if (kept === null || (store !== undefined && kept.identity !== store.identity())) {
      readerRestoreDone = true;
      return;
    }
    if (!readerPlaceFresh(kept, Date.now())) {
      clearReaderPlace();
      readerRestoreDone = true;
      return;
    }
    if (!readerVoiceStands(kept, selectedVoiceIdentity())) return;
    if (kept.channel !== deps.selectedChannelId()) return;
    if (readingRowsOf(kept.id).length === 0 &&
        !listRows("discord-log").some((row) => idsOf(row as HTMLElement).includes(kept.id))) return;
    readerRestoreDone = true;
    readingMode = kept.readingMode;
    // `resumeReader` judges the digest, as it does a thread carry's, so an edit or a
    // deleted part restarts at the message by one rule on every return.
    resumeReader({ id: kept.id, parts: kept.parts, part: kept.part, block: kept.block, chunk: kept.chunk,
      // Held, whatever the page left it doing: the gesture Resume takes is the reader's.
      paused: true, heardMs: kept.heardMs, heardDone: kept.heardDone, sentence: kept.sentence,
      channel: kept.channel, voice: kept.voice, selectedVoice: kept.selectedVoice,
      digest: kept.digest, pace: kept.pace },
    "resume", true);
  }

  /** Fetch the audio for one message. Bytes, not JSON, so it cannot go through `api`. */
  async function fetchSpeech(channel: string, id: string) {
    // Nothing at all when no pace was chosen, so the server borrows the agent's. Sending 100 would
    // silently OVERRIDE an agent configured to speak faster, which is the bug this avoids.
    const speed = paceOf();
    const params = new URLSearchParams();
    if (speed !== null) params.set("speed", speed.toFixed(2));
    if (readAudioSource === "wit" && witVoice) params.set("voice", witVoice);
    const pace = params.toString() ? `?${params.toString()}` : "";
    // `#3469` review: bytes keep this out of `api`, not out of the credential. The
    // capture goes out with the request, a superseded answer is nobody's however
    // it landed, and the failure body's code is judged by the same session, so an
    // invalid token met here ends what it read and a scoped one keeps it.
    const session = deps.credential?.();
    const capture = session?.capture();
    // A session that captured nothing stood this fetch down (`#3469` fold):
    // a replacement it just noticed, no token, or a refused one.
    if (session && !capture) throw credentialStaleError();
    const stands = (): void => {
      if (session && capture && !session.stands(capture)) throw credentialStaleError();
    };
    let response;
    try {
      response = await deps.fetch(
        deps.withThreadQuery(`/api/v1/channels/${encodeURIComponent(channel)}/messages/${encodeURIComponent(id)}/speak${pace}`, deps.threadForMessageId(id)),
        { method: "POST", headers: { Authorization: `Bearer ${capture ? capture.token : deps.token()}` } }
      );
    } catch (error) {
      stands();
      throw error;
    }
    stands();
    if (!response.ok) {
      // The FAILURE body is JSON even though the success body is audio, so the reason survives.
      // The shared refusal body judges it (`#3469` fold): speech used to parse
      // its own and take any string `error`, so a gateway spelling
      // `unauthenticated` without the rest of this server's body could wipe
      // the page here where the client would have kept every row.
      let detail = `HTTP ${response.status}`;
      let code: string | null = null;
      try {
        const body = refusalBodyOf(await response.text());
        if (body) {
          if (body.detail) detail = body.detail;
          code = body.error !== "" ? body.error : null;
        }
      } catch (_error) {
        // A failure body that can't be read is not worth a second failure; the status still says something.
      }
      stands();
      if (session && capture) session.refuse(capture, response.status, code);
      throw new Error(detail);
    }
    let bytes;
    try {
      bytes = await response.blob();
    } catch (error) {
      // The body takes the fetch's guard (`#3469` fold), as the client's
      // does. A connection that dropped mid-body used to escape raw, with
      // neither `credentialStale` nor a refusal on it, so a read the forget
      // had already stopped still put a failure banner up.
      stands();
      throw error;
    }
    stands();
    if (session && capture) session.noteAnswered(capture);
    return bytes;
  }

  /**
   * Report only clocks for a prepared read. The ticket already authorizes this one observation. Also one
   * of the two clocks a prepared URL's deadline is kept on (`speechDeadlineNow`): monotonic where the
   * browser has one.
   */
  function speechTimingNow() {
    return typeof performance !== "undefined" && typeof performance.now === "function"
      ? performance.now()
      : Date.now();
  }

  /**
   * Now on both clocks a prepared URL's deadline is kept on (`preparedSpeech`): the monotonic one,
   * which no clock change moves, and the wall clock, which goes on while a phone sleeps.
   * `#290 speech-ticket-refresh`.
   */
  function speechDeadlineNow() {
    return { mono: speechTimingNow(), wall: Date.now() };
  }

  /**
   * A fresh opaque id for one tap. The server speaks one read at a time on a shared session: a
   * request naming a NEW selection interrupts whatever is still being generated, while the parts of
   * one combined row share an id and play in order.
   */
  function speechSelection() {
    const bytes = new Uint8Array(8);
    if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
      crypto.getRandomValues(bytes);
    } else {
      for (let at = 0; at < bytes.length; at += 1) bytes[at]! = Math.floor(Math.random() * 256);
    }
    return `tap-${Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
  }

  /**
   * `#548 cloud-read-failures`. Tell the server why the page stopped a read, under the read's ticket,
   * so the failure is in its log and diagnostics as well as on the phone. Never fails the page.
   */
  function reportSpeechFailure(url: string | null | undefined, reason: unknown, detail: unknown, block: number | null = null,
      telemetry: { recoverable?: boolean; retried?: boolean; outcome?: string } | null = null) {
    if (typeof url !== "string" || !url.startsWith("/api/v1/speech/")) return;
    deps.fetch(`${url}/failure${block === null ? "" : `?block=${block}`}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        reason: String(reason).replace(/[^a-z0-9_-]/gu, "") || "failed", detail: String(detail).slice(0, 300),
        // `#2056`: the page's judgement of the failure, for the server's
        // per-day counters: worth retrying, retried, and how it ended.
        ...(telemetry === null ? {} : {
          ...(telemetry.recoverable === undefined ? {} : { recoverable: telemetry.recoverable }),
          ...(telemetry.retried === undefined ? {} : { retried: telemetry.retried }),
          ...(telemetry.outcome === undefined ? {} : { outcome: telemetry.outcome }),
        }),
      }),
      keepalive: true,
    }).catch(() => {});
  }

  /**
   * `#548 cloud-read-failures`. Why the server says this read's audio stream failed, when it kept a
   * reason (the voice failed the read after its first audio); null when it kept none, or cannot say.
   *
   * @param {string | undefined} url the read's prepared URL
   * @param {number | null} block the block read, or null for the whole message
   * @returns {Promise<string | null>}
   */
  async function speechStreamFailure(url: string | null | undefined, block: number | null) {
    if (typeof url !== "string" || !url.startsWith("/api/v1/speech/")) return null;
    try {
      const response = await deps.fetch(`${url}/failure${block === null ? "" : `?block=${block}`}`, { cache: "no-store" });
      if (!response.ok) return null;
      const answer = JSON.parse(await response.text());
      const detail = String((answer && answer.detail) || "").trim();
      return detail || null;
    } catch (_error) {
      return null;
    }
  }

  /** The message the last failed cloud read was of, for Read with device voice; null when none. */
  let deviceRetryParts: string[] | null = null;

  /** `#1039 documents-read-parity`: the document of the last failed cloud document read, and its block. */
  let deviceRetryDocument: { payload: DocumentPayload; block: number | null; piece: number } | null = null;

  /**
   * `#548 cloud-read-failures`. The owner, 2026-10-26: with the voice's speech access expired, the
   * page opened the scrubber and "read" through the message in silence. A cloud read the voice fails —
   * silence, no speech in time, an error answer — STOPS: the scrubber closes, nothing is archived, the
   * reason is said in short words and stays up, and Read with device voice reads that message by the
   * phone's own voice. `report` tells the server (`reportSpeechFailure`).
   */
  function cloudReadFailed(reason: string, detail: unknown, parts: string[],
      report: ((reason: string, text: string) => void) | null = null, autoplayed = false) {
    noteReadStop("error");
    stopReading();
    if (readingMode) setReadState("failed");
    // The server's own word for a turn of silence (`conversation_speech_silent`), or the voice's
    // (`speech_silent`), is the silence this page detects itself, and is said and reported as one.
    if (/speech_silent/u.test(String(detail))) reason = "silent";
    // The reader tapped another message: say why this one was tried at all.
    const text = (autoplayed ? "Autoplay went on to the next message. " : "") + cloudFailureText(reason, detail);
    deps.setStatus(text);
    deps.showError(text, { stay: true });
    deviceRetryParts = Array.isArray(parts) && parts.length > 0 ? parts.slice() : null;
    deviceRetryDocument = null;
    deps.el("read-on-device").hidden = deviceRetryParts === null || browserSpeechEngine() === null;
    if (report) report(reason, text);
  }

  /**
   * `#1039 documents-read-parity`. {@link cloudReadFailed} for a document: the same stop, the same
   * short words, and Read with device voice replaying the document's own texts from `block`. The
   * payload is stashed apart from a message's retry parts, which name rows a document is not in.
   */
  function cloudDocumentFailed(reason: string, detail: unknown, payload: DocumentPayload, block: number | null,
      report: ((reason: string, text: string) => void) | null = null, piece = 0) {
    noteReadStop("error");
    stopReading();
    // `#3397`: a failure tells its own payload, whoever raised it — a
    // synchronous one inside a jump still has the flag up, and the stop
    // above rightly said nothing on a jump's behalf.
    if (pendingDocument === payload) clearDocumentSurface(payload);
    setReadState("failed");
    if (/speech_silent/u.test(String(detail))) reason = "silent";
    const text = cloudFailureText(reason, detail);
    deps.setStatus(text);
    deps.showError(text, { stay: true });
    deviceRetryParts = null;
    deviceRetryDocument = { payload, block, piece };
    deps.el("read-on-device").hidden = browserSpeechEngine() === null;
    if (report) report(reason, text);
  }

  /**
   * Read with device voice: the message whose cloud read failed, by the device voice, this once. The
   * voice selected stays the cloud's; the switch beside Read changes it for every read.
   */
  function readOnDevice() {
    const retryDocument = deviceRetryDocument;
    deviceRetryDocument = null;
    const parts = deviceRetryParts;
    deviceRetryParts = null;
    deps.clearError();
    if (retryDocument) {
      // `#1039 documents-read-parity`: the document again by the device voice, from its block.
      const heldVoice = { playback: readAloudPlayback, voiceName: readAloudLabel };
      readAloudPlayback = "browser";
      readAloudLabel = "Device voice";
      try {
        deps.guardQuietly(() => readDocument(retryDocument.payload, { part: 0, block: retryDocument.block, piece: retryDocument.piece }))();
      } finally {
        readAloudPlayback = heldVoice.playback;
        readAloudLabel = heldVoice.voiceName;
      }
      return;
    }
    if (!parts) return;
    const held = { playback: readAloudPlayback, voiceName: readAloudLabel };
    readAloudPlayback = "browser";
    readAloudLabel = "Device voice";
    try {
      // Everything that reads the selection happens before `readAloud` first awaits.
      deps.guardQuietly(() => readAloud(parts))();
    } finally {
      readAloudPlayback = held.playback;
      readAloudLabel = held.voiceName;
    }
  }

  function reportSpeechPlayback(url: string | null | undefined, timing: Record<string, number>, block: number | null = null) {
    if (typeof url !== "string" || !url.startsWith("/api/v1/speech/")) return;
    // `#376 read-aloud-blocks`. A block is its own request, with its own server timing.
    deps.fetch(`${url}/timing${block === null ? "" : `?block=${block}`}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(timing),
      keepalive: true,
    }).catch(() => {
      // Telemetry must never turn successful audio into a visible failure.
    });
  }

  /**
   * PLAYING A PREPARED READ AS IT ARRIVES, which an `<audio src>` will not do.
   *
   * A media element buffers a streamed WAV by BYTES before it reports anything: Chromium reads about
   * 225 KB of samples before `loadedmetadata`, whatever their rate. A read arrives at speaking pace —
   * 24 kHz, 16-bit, mono is 48 KB a second — so the reader sat through 4.7 seconds of silence after
   * the server already had audio. The other containers a browser streams wait about as long. So the
   * page fetches the prepared URL itself and schedules each piece of PCM on a Web Audio context as
   * it lands, which is how the voice conversation already plays its answers.
   *
   * It answers to exactly the part of `<audio>` that `readAloud` and `stopReading` use — `play`,
   * `pause`, and `loadeddata` / `playing` / `ended` / `error` — so every rule about tickets, parts,
   * stopping and archiving applies to it unchanged. Pausing ABORTS the fetch, because closing the
   * response is still what tells the server to interrupt the agent.
   */
  // A read arrives at speaking pace, so the audio banked before the first sample is the whole
  // cushion against a network stall. A tenth of a second made every hiccup on a highway audible; half
  // a second costs that much more before the first word and survives the common short dropout.
  const STREAM_START_LEAD_SECONDS = 0.5;
  /** An underrun doubles the lead, up to this, so a jittery network costs one gap rather than many. */
  const STREAM_MAX_LEAD_SECONDS = 4;
  /** A WAV header larger than this is not one this page will wait for. */
  const STREAM_HEADER_LIMIT_BYTES = 64 * 1024;
  /**
   * The first sample at least this loud (of full scale, about -34 dBFS) is where speech begins.
   *
   * `#191 read-aloud-first-lag`. A read's audio opens with silence: in every read measured, speech
   * began 0.55 to 0.8 s after the first frame. `playing` counts that silence as audible, so the
   * page also reports when the first sample this loud was due at the speaker. Quiet room tone sits
   * far below this level and the start of a spoken word far above it.
   */
  const SPEECH_ONSET_LEVEL = 0.02;
  /** How long a report waits, after `playing`, to learn when speech began before it goes anyway. */
  const SPEECH_ONSET_WAIT_MS = 5000;
  /**
   * `#548 cloud-read-failures`. A 10 ms window of a read's PCM whose RMS is above this (of full scale:
   * 500 of 32768) is speech. A voice service whose speech access is denied answers with about 0.85 s
   * of silent PCM and a completed turn, never an error, so loudness is the evidence, not bytes.
   */
  const SPEECH_RMS_LEVEL = 500 / 0x8000;

  let readAloudContext: AudioContext | null = null;
  let readAloudWantsOutput = false;
  /** The pending suspension of the context after a read, while it is kept alive (`#1800`). */
  let readAloudQuietTimer: ReturnType<typeof setTimeout> | null = null;

  /** `#1800`: the silence before a cold chunk, and how long the output stays alive after a read. */
  const readPrerollMs = (): number => deps.deviceSettings().get(DEVICE_SETTINGS.readPrerollMs);
  const readKeepAliveMs = (): number => deps.deviceSettings().get(DEVICE_SETTINGS.readKeepAliveMs);

  /** A new read wants the output: the keep-alive suspension it was waiting out is cancelled. */
  function cancelReadAloudQuiet() {
    if (readAloudQuietTimer !== null) {
      clearTimeout(readAloudQuietTimer);
      readAloudQuietTimer = null;
    }
  }

  /**
   * The context read-aloud plays through, resumed. Null where a fetch cannot be streamed into Web
   * Audio, and the caller then uses `<audio>`. Called from the tap itself as well as from `play`,
   * because a browser only lets a context start inside a gesture.
   */
  function readAloudAudioContext() {
    if (typeof ReadableStream === "undefined" || typeof AbortController !== "function") return null;
    const Context = deps.browserPorts().audio.contextClass();
    if (!Context) return null;
    // A browser may close the context under a long-held read (`#434 read-aloud-pause`): a closed
    // one never resumes, so the next read makes a fresh one rather than failing on it for good.
    if (readAloudContext !== null && readAloudContext.state === "closed") readAloudContext = null;
    if (readAloudContext === null) {
      try {
        readAloudContext = new Context();
      } catch (_error) {
        return null;
      }
    }
    // Not while the reader has paused: the clock stays stopped until they play. `#376`.
    const paused = nowPlaying !== null && nowPlaying!.paused === true;
    readAloudWantsOutput = !paused;
    if (!paused) cancelReadAloudQuiet();
    if (readAloudContext.state === "suspended" && !paused && typeof readAloudContext.resume === "function") {
      readAloudContext.resume().catch(() => {});
    }
    return readAloudContext;
  }

  /**
   * Nothing is being read: let the device's audio output go rather than hold it open in silence —
   * but not at once (`#1800`). The context stays alive for the keep-alive (`readKeepAliveMs`,
   * 25 s unless the reader chose otherwise), rendering silence, so a read that follows —
   * autoplay's next message, the next tap — never starts on a sleeping sink. The cost is the
   * output path (and a Bluetooth sink's connection) held for those seconds after each read.
   * A new read cancels the wait (`cancelReadAloudQuiet`); 0 suspends at once, as before.
   */
  function quietReadAloudContext(atOnce = false) {
    readAloudWantsOutput = false;
    cancelReadAloudQuiet();
    if (readAloudContext === null || readAloudContext.state !== "running"
      || typeof readAloudContext.suspend !== "function") return;
    const context = readAloudContext;
    const suspend = () => {
      readAloudQuietTimer = null;
      if (readAloudWantsOutput || readAloudContext !== context) return;
      context.suspend().then(() => {
        // A new read may have asked to resume before this asynchronous suspension completed.
        // Honor the latest intent, including a subsequent Stop or Pause, when it settles.
        if (readAloudWantsOutput && readAloudContext === context && typeof context.resume === "function") {
          context.resume().catch(() => {});
        }
      }).catch(() => {});
    };
    const keepAliveMs = atOnce ? 0 : readKeepAliveMs();
    if (keepAliveMs <= 0) {
      suspend();
      return;
    }
    readAloudQuietTimer = setTimeout(suspend, keepAliveMs);
    // A page test's process holds no timer open for a suspension nobody is waiting for.
    const timer = readAloudQuietTimer as unknown as { unref?: () => void };
    if (typeof timer.unref === "function") timer.unref();
  }

  function streamingPlayer(url: string, context: AudioContext, clock = readClock(), skipMs = 0) {
    // `#2625 vibe-talk-read-aloud-block0-asked-twice`. A resumed or carried read's first part
    // is played from what was already heard: that much of its audio, as it is decoded, is
    // dropped instead of scheduled, so the voice carries on where it left off.
    let skipLeftMs = Math.max(0, skipMs);
    const listeners = new Map<string, ((...details: unknown[]) => void)[]>();
    const emit = (type: string, ...details: unknown[]) => {
      for (const fn of listeners.get(type) || []) fn(...details);
    };
    const abort = new AbortController();
    const waiting: AudioBuffer[] = []; // decoded before `play`: a later part, fetched while the one before plays
    const sounding = new Set<AudioBufferSourceNode>();
    let wanted = false;
    let finished = false;
    let over = false; // paused, failed or ended: nothing more is heard or announced
    let loaded = false;
    let announced = false;
    let spoke = false;
    // `#548 cloud-read-failures`. Whether any sample that has arrived, played or not, was speech.
    let voiced = false;
    let drained = false;
    // Where this part's audio begins and ends on the audio clock, as far as it has arrived.
    let firstAt: number | null = null;
    let lastEnd = 0;
    // `reader-highlight-sync`: where the SPEECH begins and ends on the clock (first and last
    // loud samples), how much audio a resume's skip dropped, and where in the original audio
    // its speech began — so the light maps text onto the loud stretch, never the silence.
    let speechFirstAt: number | null = null;
    let speechLastAt: number | null = null;
    let audioSeen = 0;
    let onsetAudio: number | null = null;
    let dropped = 0;
    // Where on the audio clock this part fell silent between its first sample and its last, each
    // `[from, to]`: its underruns. `#472 gate-flake-hardening`.
    const gaps: [number, number][] = [];
    // `#3509 elevenlabs-marker-drift`: the quiet stretches inside the
    // scheduled audio itself, on the audio clock — the pauses the voice
    // left between its sentences, which the sentence cursor judges the
    // character shares against. An underrun is a gap above, never one of
    // these, because no sample of it was ever the voice's.
    const pauses: [number, number][] = [];
    let lead = STREAM_START_LEAD_SECONDS;

    const silence = () => {
      over = true;
      abort.abort();
      for (const node of sounding) {
        try {
          node.stop();
        } catch (_error) {
          // Already finished.
        }
      }
      sounding.clear();
      waiting.length = 0;
    };
    // `#487 read-aloud-recovery`. Why, for the read to tell a part that was cut off or whose ticket is
    // gone ("lost": worth starting again) from one refused or malformed (which would only fail again).
    const fail = (why = "refused", detail = "") => {
      if (over) return;
      silence();
      emit("error", why, detail);
    };
    const endIfDone = () => {
      if (over || !finished || !wanted || waiting.length > 0 || sounding.size > 0) return;
      over = true;
      emit("ended");
    };
    // Every sample is scheduled: what plays next can be scheduled after it. Said once.
    const drainIfDone = () => {
      if (over || drained || !finished || !wanted || waiting.length > 0) return;
      drained = true;
      emit("drained");
    };
    // `#1800`: buffers wait here while the context is suspended, and are scheduled only once
    // `resume()` has resolved and the context reports running, against the clock as it stands
    // then — never against a frozen `currentTime`, which would spend the cushion standing still.
    let resuming: Promise<void> | null = null;
    const pump = () => {
      if (over || !wanted) return;
      // A held read's clock stays stopped: only `resumeReading` starts it again, and this
      // player is scheduled by the `play()` that follows. An idle (not held) suspension is
      // the cold start the pre-roll exists for, and is resumed here.
      const held = readerIntent.held() || (nowPlaying !== null && nowPlaying.paused === true);
      if (!held && context.state === "suspended" && typeof context.resume === "function") {
        if (resuming === null) {
          resuming = Promise.resolve(context.resume()).catch(() => {}).then(() => {
            resuming = null;
            pump();
          });
        }
        return;
      }
      while (waiting.length > 0) schedule(waiting.shift()!);
      drainIfDone();
      endIfDone();
    };
    const schedule = (buffer: AudioBuffer) => {
      // `reader-highlight-sync`: the original audio's own onset, dropped samples included,
      // so a resumed part knows how much of its speech the skip held.
      if (onsetAudio === null) {
        const onset = loudFrom(buffer);
        if (onset >= 0) onsetAudio = audioSeen + onset / buffer.sampleRate;
      }
      audioSeen += buffer.duration;
      // `#2625`: drop what a resumed read already heard, whole buffers or the head of one.
      if (skipLeftMs > 0) {
        const drop = Math.min(buffer.length, Math.round((skipLeftMs / 1000) * buffer.sampleRate));
        skipLeftMs -= (drop / buffer.sampleRate) * 1000;
        dropped += drop / buffer.sampleRate;
        if (drop >= buffer.length) return;
        if (drop > 0) {
          const rest = context.createBuffer(buffer.numberOfChannels, buffer.length - drop, buffer.sampleRate);
          for (let channel = 0; channel < buffer.numberOfChannels; channel += 1) {
            rest.getChannelData(channel).set(buffer.getChannelData(channel).subarray(drop));
          }
          buffer = rest;
        }
      }
      const node = context.createBufferSource();
      node.buffer = buffer;
      node.connect(context.destination);
      const now = context.currentTime;
      // `#1800`: a cold start — no contiguous predecessor on the shared clock — is preceded by
      // the pre-roll silence, which a sleeping Bluetooth sink may clip instead of speech. A
      // block beginning where its predecessor ends is gapless and gets none.
      let cold = false;
      if (!announced) {
        cold = clock.playAt <= now + 0.005;
        // A part's first piece: where the part before it ends, or the cushion ahead of now, whichever
        // is later. `#376 read-aloud-blocks`. Where the voice generates faster than it speaks, the
        // next block is waiting before this one ends and follows it without a gap; where it speaks
        // as it generates, each block's own first-audio wait is a pause at the boundary, and the
        // cushion against a network stall is never spent on it.
        clock.playAt = Math.max(clock.playAt, now + lead);
      } else if (clock.playAt < now + 0.005) {
        // An underrun: start again a longer lead ahead.
        lead = Math.min(STREAM_MAX_LEAD_SECONDS, lead * 2);
        const ranOut = clock.playAt;
        clock.playAt = now + lead;
        if (firstAt !== null) gaps.push([Math.max(ranOut, firstAt), clock.playAt]);
      }
      const playAt = clock.playAt;
      // The pre-roll itself, where this start is cold: silence the sink wakes on, in place
      // ahead of the chunk's own first sample, which is scheduled whole after it.
      let speechAt = playAt;
      const silenceMs = chunkStartSilenceMs(cold, readPrerollMs());
      const silenceFrames = silenceFrameCount(silenceMs, context.sampleRate);
      if (silenceFrames > 0) {
        const hushNode = context.createBufferSource();
        hushNode.buffer = context.createBuffer(1, silenceFrames, context.sampleRate);
        hushNode.connect(context.destination);
        hushNode.start(playAt);
        sounding.add(hushNode);
        hushNode.onended = () => {
          sounding.delete(hushNode);
          endIfDone();
        };
        speechAt = playAt + hushNode.buffer.duration;
      }
      node.start(speechAt);
      recordPauses(buffer, speechAt);
      const startsInMs = Math.round((speechAt - now + (context.outputLatency || 0)) * 1000);
      const onset = loudFrom(buffer);
      if (onset >= 0) {
        if (speechFirstAt === null) speechFirstAt = speechAt + onset / buffer.sampleRate;
        speechLastAt = Math.max(speechLastAt || 0, speechAt + (loudTo(buffer) + 1) / buffer.sampleRate);
      }
      if (!spoke && onset >= 0) {
        spoke = true;
        // In how many milliseconds the first loud sample reaches the speaker. Said NOW, as a
        // number, rather than on a timer: the reader is owed this figure even if they stop first.
        emit("speech", startsInMs + Math.round((onset / buffer.sampleRate) * 1000));
      }
      clock.playAt = speechAt + buffer.duration;
      // The first SAMPLE, after any pre-roll: the silence the sink wakes on is not audio.
      if (firstAt === null) firstAt = speechAt;
      lastEnd = clock.playAt;
      sounding.add(node);
      node.onended = () => {
        sounding.delete(node);
        endIfDone();
      };
      if (!announced) {
        announced = true;
        // `playing` is when the first sample is due at the speaker, not when it was queued: on the
        // audio clock, so a pause in between holds it back as long as it holds the sample back.
        announceAt(speechAt, startsInMs);
      }
    };
    /**
     * Say `playing` when the audio clock reaches `due` at the speaker. `#376 read-aloud-blocks`:
     * the highlight follows the voice, not the wall clock.
     *
     * `#3398 highlighted-paragraph-hold`. The timer is only a wakeup, and no wakeup decides the
     * outcome: every check recomputes what's left from `context.currentTime`, because a pause
     * can begin and end before a timer fires, or hold the clock while it fires — and the drained
     * cascade schedules segments arbitrarily far ahead, so trusting the wall clock could light
     * one minutes early. `outputLatency` is reread each time too, since the route to the speaker
     * can change under a read; a rise pushes the announcement back, while a fall can only leave
     * it to the wakeup already armed, never make it early. A held clock doesn't advance, and
     * nor does one the browser names as anything but running — suspended, or Safari's
     * `interrupted`, which freezes `currentTime` with no hold or suspension to see — so those
     * cases poll at a bounded 250 ms instead of arming a timer for time the clock isn't keeping,
     * which a segment a few milliseconds from due would otherwise rearm every few milliseconds,
     * and they don't announce until the read is going again. A context that names no state at all
     * isn't read as stopped, since nothing would ever name it running either: its clock decides,
     * exactly as a running one's does. A closed one is given up instead of polled, because it
     * never resumes (see `readAloudAudioContext`) and this player's samples won't sound on it.
     * A held read's recovery, or the next read, is what makes a fresh context.
     */
    const announceAt = (due: number, inMs: number) => {
      const check = () => {
        const remainingMs = (due + (context.outputLatency || 0) - context.currentTime) * 1000;
        if (over) return;
        // The DOM type promises a state, but a context without one hands back nothing here.
        const state = context.state as string | undefined;
        if (state === "closed") return;
        if (readerIntent.held() || (state && state !== "running")) {
          setTimeout(check, 250);
          return;
        }
        if (remainingMs > 0) {
          setTimeout(check, Math.max(1, Math.round(remainingMs)));
          return;
        }
        emit("playing");
      };
      setTimeout(check, inMs);
    };
    /** The first frame of `buffer` loud enough to be speech, in any channel; -1 when none is. */
    const loudFrom = (buffer: AudioBuffer) => {
      let first = -1;
      for (let channel = 0; channel < buffer.numberOfChannels; channel += 1) {
        const samples = buffer.getChannelData(channel);
        const end = first < 0 ? samples.length : first;
        for (let frame = 0; frame < end; frame += 1) {
          if (Math.abs(samples[frame]!) >= SPEECH_ONSET_LEVEL) {
            first = frame;
            break;
          }
        }
      }
      return first;
    };
    /** The last frame of `buffer` loud enough to be speech, in any channel; -1 when none is. */
    const loudTo = (buffer: AudioBuffer) => {
      let last = -1;
      for (let channel = 0; channel < buffer.numberOfChannels; channel += 1) {
        const samples = buffer.getChannelData(channel);
        for (let frame = samples.length - 1; frame > last; frame -= 1) {
          if (Math.abs(samples[frame]!) >= SPEECH_ONSET_LEVEL) { last = frame; break; }
        }
      }
      return last;
    };
    /** Whether any 10 ms window of `buffer`, in any channel, is loud enough to be speech. */
    const voicedIn = (buffer: AudioBuffer) => {
      const window = Math.max(1, Math.round(buffer.sampleRate / 100));
      for (let channel = 0; channel < buffer.numberOfChannels; channel += 1) {
        const samples = buffer.getChannelData(channel);
        for (let start = 0; start < samples.length; start += window) {
          const end = Math.min(samples.length, start + window);
          let energy = 0;
          for (let frame = start; frame < end; frame += 1) energy += samples[frame]! * samples[frame]!;
          if (Math.sqrt(energy / (end - start)) > SPEECH_RMS_LEVEL) return true;
        }
      }
      return false;
    };
    /**
     * `#3509`: the quiet stretches of `buffer`, scheduled at `at`, into
     * `pauses`. Judged by `voicedIn`'s own 10 ms window and level — a
     * window is quiet where no channel of it is speech — because speech
     * crosses zero hundreds of times a second and a sample threshold
     * would find a pause inside every word. What a resume skipped never
     * reaches here, since only the trimmed buffer is scheduled, and a
     * stretch a chunk boundary cut in two joins back into the one pause
     * the voice left. One voiced window between quiet stretches joins
     * them too: a recorded human's breath and reverb tail measured
     * exactly that inside a paragraph pause, while no spoken syllable is
     * a single 10 ms window long, and bridging more than one started
     * joining real speech in the same measurement.
     */
    const recordPauses = (buffer: AudioBuffer, at: number) => {
      const span = Math.max(1, Math.round(buffer.sampleRate / 100));
      const channels = Array.from({ length: buffer.numberOfChannels },
        (_one, channel) => buffer.getChannelData(channel));
      let quietFrom: number | null = null;
      const close = (end: number) => {
        if (quietFrom === null) return;
        const stretch: [number, number] = [at + quietFrom / buffer.sampleRate, at + end / buffer.sampleRate];
        quietFrom = null;
        const last = pauses[pauses.length - 1];
        if (last && stretch[0] - last[1] <= span / buffer.sampleRate * 1.5) last[1] = stretch[1];
        else pauses.push(stretch);
      };
      for (let start = 0; start < buffer.length; start += span) {
        const end = Math.min(buffer.length, start + span);
        const voiced = channels.some((samples) => {
          let energy = 0;
          for (let frame = start; frame < end; frame += 1) energy += samples[frame]! * samples[frame]!;
          return Math.sqrt(energy / (end - start)) > SPEECH_RMS_LEVEL;
        });
        if (voiced) close(start);
        else if (quietFrom === null) quietFrom = start;
      }
      close(buffer.length);
    };
    const decode = (bytes: Uint8Array, channels: number, rate: number) => {
      const frames = Math.floor(bytes.length / (2 * channels));
      const buffer = context.createBuffer(channels, frames, rate);
      const view = new DataView(bytes.buffer, bytes.byteOffset, frames * 2 * channels);
      for (let channel = 0; channel < channels; channel += 1) {
        const samples = buffer.getChannelData(channel);
        for (let frame = 0; frame < frames; frame += 1) {
          samples[frame]! = view.getInt16((frame * channels + channel) * 2, true) / 0x8000;
        }
      }
      return buffer;
    };
    const run = async () => {
      let response;
      try {
        response = await deps.fetch(url, { signal: abort.signal, cache: "no-store" });
      } catch (_error) {
        fail("lost");
        return;
      }
      if (over) return;
      if (!response.ok || !response.body || typeof response.body.getReader !== "function") {
        // A ticket the server does not know: it ended, or the server restarted and forgot it.
        if (response.status === 404 || response.status === 410) {
          fail("lost");
          return;
        }
        // `#548 cloud-read-failures`. Refused: the server's reason goes with it, for the reader.
        let detail = "";
        try {
          const answer = await response.json();
          detail = String((answer && (answer.detail || answer.error)) || "");
        } catch (_error) {
          // No reason to be had: the status alone says it was refused.
        }
        if (over) return;
        fail("refused", detail);
        return;
      }
      // `#563 read-aloud-fallback-chain`: a chain names the voice that is
      // speaking this block; tell the reader when it is not the usual one.
      const spokenBy = response.headers && typeof response.headers.get === "function"
        ? response.headers.get("x-read-aloud-voice") : null;
      if (spokenBy && (pendingRead !== null || nowPlaying !== null)) {
        deps.setStatus(`Reading with ${spokenBy}.`);
      }
      const reader = response.body.getReader();
      let head: Uint8Array = /** @type {Uint8Array} */ (new Uint8Array(0));
      let layout = null;
      let carry: Uint8Array = /** @type {Uint8Array} */ (new Uint8Array(0));
      try {
        for (;;) {
          const { value, done } = await reader.read();
          if (over) return;
          if (done) break;
          let bytes: Uint8Array = /** @type {Uint8Array} */ (value);
          if (layout === null) {
            head = joinBytes(head, bytes);
            layout = wavLayout(head);
            if (layout === null) {
              if (head.length > STREAM_HEADER_LIMIT_BYTES) throw new Error("no samples in the audio");
              continue;
            }
            bytes = head.subarray(layout.dataAt);
          }
          // A chunk boundary can split a sample; the remainder waits for the next chunk.
          bytes = joinBytes(carry, bytes);
          const whole = bytes.length - (bytes.length % (2 * layout.channels));
          carry = bytes.slice(whole);
          if (whole === 0) continue;
          const buffer = decode(bytes.subarray(0, whole), layout.channels, layout.rate);
          if (!voiced) voiced = voicedIn(buffer);
          if (!loaded) {
            loaded = true;
            emit("loadeddata");
            if (over) return;
          }
          waiting.push(buffer);
          pump();
        }
      } catch (error) {
        // Includes a response cut off part-way: a read that did not arrive whole did not END, and
        // must not be archived as heard. Cut off is "lost"; audio this page cannot read is not.
        // `#2056`: a fetch the browser aborted (its connection went away) is
        // "lost" too, not malformed audio.
        const name = error && (error as { name?: unknown }).name;
        fail(name === "TypeError" || name === "AbortError" ? "lost" : "malformed");
        return;
      }
      // A body that stops inside a frame was cut short, or disagrees with its own format.
      if (!loaded || carry.length > 0) {
        fail("malformed");
        return;
      }
      finished = true;
      drainIfDone();
      endIfDone();
    };
    run();
    return {
      url,
      /** This player can tell when speech begins, and says so with a `speech` event. */
      hearsSpeech: true,
      /**
       * Whether any audio that has arrived was speech: a 10 ms window above `SPEECH_RMS_LEVEL`
       * (`#548 cloud-read-failures`; `SPEECH_ONSET_LEVEL` still times where speech begins).
       */
      heardSpeech() {
        return voiced;
      },
      /**
       * `#379 read-aloud-sentences`. Where this part plays on the audio clock: when its first sample
       * is due (null before any is), when what has arrived ends, whether that is all of it, and the
       * silences an underrun left in between (`silentBefore`).
       */
      timeline() {
        return { startsAt: firstAt, endsAt: lastEnd, finished: finished && waiting.length === 0, gaps: gaps.slice(),
          speechStartsAt: speechFirstAt, speechEndsAt: speechLastAt, offset: dropped,
          speechOffset: onsetAudio === null ? 0 : Math.max(0, dropped - onsetAudio),
          pauses: pauses.map(([from, to]) => [from, to] as [number, number]) };
      },
      addEventListener(type: string, fn: (...details: unknown[]) => void) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type)!.push(fn);
      },
      play() {
        if (!over) {
          wanted = true;
          readAloudAudioContext();
          pump();
        }
        return Promise.resolve();
      },
      pause() {
        if (!over) silence();
      },
    };
  }

  /**
   * A player for one streamed part: Web Audio as it arrives where the browser can, else `<audio>`.
   * The parts of one read share `clock`, so each begins where the one before it ends.
   */
  function streamedSpeechPlayer(url: string, clock: { playAt: number }, skipMs = 0): TransportPlayer {
    const context = readAloudAudioContext();
    if (context === null) {
      const element = deps.browserPorts().audio.element(url);
      // `#2625`: an element that can seek starts where the read was heard to; one that
      // cannot (a stream with no ranges) starts the block, as before.
      if (skipMs > 0) {
        try { (element as unknown as { currentTime: number }).currentTime = skipMs / 1000; } catch (_error) { /* unseekable */ }
      }
      return element;
    }
    return streamingPlayer(url, context, clock, skipMs);
  }

  // --- reading a message block by block: `#376 read-aloud-blocks` ---------------------------------
  //
  // The owner listens to long messages in the car. A message of paragraphs and bullets used to be read
  // as one stretch, with no way to see or change where in it the voice was. Now each message is read
  // in the BLOCKS it is drawn as — a paragraph, a heading, a list item, a block quote; a code block as a
  // short description, a table a row at a time (`#847`) — one request per block, so the block being read
  // can be lit, counted ("2 of 5") and moved between: a tap on another block of the message being read,
  // Previous and Next, and the media keys a steering wheel or a headset sends.
  //
  // THE SERVER DECIDES WHAT EACH BLOCK SAYS, from the message itself, and lists the blocks' kinds in
  // drawing order (`source_blocks` in src/render.rs). The page finds the same blocks in the body it
  // drew by the same rule (`readingBlocks`) and lights block k. When the two lists of kinds differ the
  // read still goes block by block, with the row lit and counted, and no block lit.
  //
  // NO GAP AT A BOUNDARY: the next block is asked for as soon as the current one has audio, so on a
  // provider with one session it is generated the moment the current one is; and it is scheduled on
  // the same audio clock, to begin where the current one ends (`readClock`).

  // `speechSegments`, what one read plays in order, is in web/src/core/speech/ (`#624
  // voice-page-modularity`).

  /** The element each block kind is drawn as: src/render.rs `html_block_kinds`, the same rule. */
  const READING_BLOCK_KINDS = new Map([
    ["p", "paragraph"], ["h1", "heading"], ["h2", "heading"], ["h3", "heading"], ["h4", "heading"],
    ["h5", "heading"], ["h6", "heading"], ["blockquote", "quote"], ["pre", "code"], ["table", "table"],
  ]);

  /**
   * The blocks one drawn body holds, in order, as `{element, kind}`. A `p`, a heading, a block quote,
   * a `pre` and a table are each one block with nothing inside them another; a list item is one
   * block, and the items of the lists nested in it are blocks of their own; lists are walked through.
   * The server walks its rendering by exactly this rule (`html_block_kinds`).
   */
  function readingBlocks(box: Element) {
    const found: { element: Element; kind: string }[] = [];
    const walk = (node: Element, inside: string) => {
      for (const kid of node.children || []) {
        const tag = String((kid as Element).tagName || "").toLowerCase();
        if (tag === "ul" || tag === "ol" || (inside === "blocks" && tag === "div")) {
          walk(kid, "blocks");
          continue;
        }
        if (inside !== "blocks") continue;
        if (tag === "li") {
          found.push({ element: kid, kind: "item" });
          walk(kid, "lists");
          continue;
        }
        const kind = READING_BLOCK_KINDS.get(tag);
        if (kind) found.push({ element: kid, kind });
      }
    };
    walk(box, "blocks");
    return found;
  }

  /** The attribute on the block being read. An attribute, so nothing about the body's classes moves. */
  const READING_BLOCK_ATTRIBUTE = "data-reading-block";

  /**
   * The drawn blocks of message `part` of `row` (`part` counts the row's messages), one per block the server prepared it as, when they
   * are the blocks it was prepared in; null when it was not prepared in blocks or the two disagree.
   *
   * `#486 read-aloud-pieces`. A prepared block is a PIECE of a drawn one (`element`, `piece` of
   * `pieces`); a server from before pieces lists one per drawn block, each its own element. Each entry
   * here is `{element, kind, piece, pieces, alone}`: the drawn element it is lit as, which of its pieces,
   * and whether it is the message's one block (`read-chunk-balance`).
   */
  function preparedBlocksOf(row: Element, part: number) {
    const body = childByClass(row, "body");
    const box = body && body.children ? body.children[part]! : null;
    const id = idsOf(row)[part]!;
    // The read in progress keeps the blocks it was prepared in; any other row asks what is prepared.
    // `#2058`: a jump in flight keeps them too, though its re-prepare may have forgotten the entry.
    // `#3416`: found by the message, never by place — a read of a grouped row's unread parts
    // counts its parts from the first unread one, and the row counts from its archived head.
    const kept = (parts: readonly string[] | undefined, blocks: Playing["blocks"]) => {
      const at = id && parts ? parts.indexOf(String(id)) : -1;
      return at >= 0 && blocks ? blocks[at] : null;
    };
    const entry = id ? preparedSpeech.get(String(id)) : null;
    const listed = kept(nowPlaying?.parts, nowPlaying?.blocks) ||
      kept(jumpPaint?.parts, jumpPaint?.blocks) || (entry && entry.blocks);
    if (!box || !listed) return null;
    const drawn = readingBlocks(box);
    const elementOf = (block: PreparedBlock, index: number) => (Number.isInteger(block.element) ? block.element as number : index);
    // Every drawn block in order, each listed at least once and only with its own kind.
    let next = 0;
    for (const [index, block] of listed.entries()) {
      const at = elementOf(block, index);
      if (at !== next && at !== next - 1) return null;
      if (!drawn[at] || drawn[at]!.kind !== block.kind) return null;
      next = at + 1;
    }
    if (next !== drawn.length) return null;
    return listed.map((block, index) => ({
      element: drawn[elementOf(block, index)]!.element,
      kind: block.kind,
      piece: Number.isInteger(block.piece) ? block.piece as number : 0,
      pieces: Number.isInteger(block.pieces) ? block.pieces as number : 1,
      // `read-chunk-balance`: the message is one block, which the server cut finer (`readPieces`).
      alone: drawn.length === 1,
    }));
  }

  /**
   * `#3416`: the drawn blocks of part `part` of a read of `parts`, in `row`. The read's part
   * becomes the row's by the message it names, so a read beginning at a grouped row's unread
   * half lights that half, and a tap's row part (`preparedBlocksOf`) keeps its own meaning.
   */
  function preparedBlocksOfRead(row: Element, parts: readonly string[], part: number) {
    const id = parts[part];
    const at = id ? idsOf(row).indexOf(String(id)) : -1;
    return at < 0 ? null : preparedBlocksOf(row, at);
  }

  /**
   * `reader-huge-msg-scroll`. The drawn block the read in progress is on in `row`,
   * where it has one: what a taller-than-port row is followed by where no sentence
   * is lit (no highlight API, or the light between blocks), so a block boundary
   * never pulls the whole huge row back to its top or its middle.
   */
  function currentReadingBlock(row: Element): HTMLElement | null {
    const playing = nowPlaying;
    if (playing === null || !playing.segments || !rowHoldsRead(row, playing.id)) return null;
    const segment = playing.segments![playing.segment!]!;
    if (!segment || segment.block === null) return null;
    const drawn = preparedBlocksOfRead(row, playing.parts, segment.part);
    const block = drawn ? drawn[segment.block!]! : null;
    return block ? block.element as HTMLElement : null;
  }

  /** Light the block being read in `row`, and only that one. The row is marked while one is lit. */
  function markReadingBlock(row: Element) {
    if (row.getAttribute("data-reading-marked") !== null) {
      const clear = (node: Element) => {
        for (const kid of node.children || []) {
          if (kid.getAttribute && kid.getAttribute(READING_BLOCK_ATTRIBUTE) !== null) {
            kid.removeAttribute(READING_BLOCK_ATTRIBUTE);
          }
          clear(kid);
        }
      };
      clear(row);
      row.removeAttribute("data-reading-marked");
    }
    // `#2058`: a jump in flight paints its target block from the paint, not the voice.
    const playing = nowPlaying ?? (jumpPaint === null ? null
      : { id: jumpPaint.id, parts: jumpPaint.parts, segments: jumpPaint.segments, segment: jumpPaint.segment });
    if (playing === null || !playing.segments || !rowHoldsRead(row, playing.id)) return;
    const segment = playing.segments![playing.segment!]!;
    if (!segment || segment.block === null) return;
    const drawn = preparedBlocksOfRead(row, playing.parts, segment.part);
    const block = drawn ? drawn[segment.block!]! : null;
    if (!block) return;
    block.element.setAttribute(READING_BLOCK_ATTRIBUTE, "current");
    row.setAttribute("data-reading-marked", "");
  }

  // --- the sentence being read: `#379 read-aloud-sentences` -----------------------------------------
  //
  // Inside the block being read, the sentence being said is lit too. NOT by another request per
  // sentence: on a voice that speaks as it generates, every request boundary is a pause as long as
  // the voice's first audio (`#376`), and a pause at every full stop would be worse than none. The
  // block's audio is one stream, so the sentence is found from where the reader is in that
  // audio: each boundary takes the pause the voice left near its share of the block's characters,
  // and the share itself only where the audio holds no such pause (`#3509
  // elevenlabs-marker-drift`, because one block's sentences aren't all said at the same speed).
  // How long the block is comes from its audio once all of it has arrived; until then, from
  // how many characters it says at the speaking rate the voice was last measured at.
  //
  // Lit with the CSS Custom Highlight API, which marks a range of text without touching the body the
  // server rendered. A browser without it lights the block alone, as before.

  /** The highlight's name; web/voice.css styles `::highlight(read-aloud-sentence)`. */
  const SENTENCE_HIGHLIGHT = "read-aloud-sentence";
  /** Seconds of speech per character said, until a block of this voice has been measured (`#47`). */
  const READ_SECONDS_PER_CHAR = 0.068;
  /** How often the sentence is looked for again while a block plays. */
  const SENTENCE_STEP_MS = 150;
  /**
   * `reader-highlight-sync`. The speaking rate measured from speech alone, weighted by the
   * characters it was measured over (capped, so a voice's recent blocks rule) and keyed by
   * pace, source and voice: a short bullet's silence no longer inflates it, and a pace or
   * voice change never inherits the old rate. Null until a block has arrived whole.
   */
  let learnedRate: { key: string; secondsPerChar: number; chars: number } | null = null;
  const speakingRateKey = () => `${paceToRead()}|${readAudioSource}|${witVoice}`;
  const speakingPerChar = () => learnedRate !== null && learnedRate.key === speakingRateKey()
    ? learnedRate.secondsPerChar
    : READ_SECONDS_PER_CHAR / (paceOf() ?? 1);
  let sentenceTimer: ReturnType<typeof setTimeout> | null = null;
  /** The sentence lit now, as "row part block index", so an unchanged one is not set again. */
  let litSentence = "";
  /** The first text node of each row's sentences when it was lit (`showReadingSentence`). */
  let litSentenceNodes: Node[] = [];
  /** `#821 voice-page-read-aloud-react`. The lit sentence's words and its range in the first row, with the light. */
  let litSentenceText = "";
  let litSentenceRange: Range | null = null;
  /**
   * `#821 voice-page-read-aloud-react`. What the last pause held, captured as it held (`holdReadingSentence`):
   * a snapshot, so React replies to the words that were heard whatever is drawn again after. Null while the
   * read plays, or with nothing it could hold.
   */
  let heldSentence: HeldSentence | null = null;
  /** `#821`. What the held words are drawn in (their range, or their block), to find them again at React's press. */
  let heldAnchor: { getBoundingClientRect(): DOMRect } | null = null;
  /**
   * `#1967 vibe-talk-reader-pause-on-any-composer`. Whether the current hold is a reply composer's
   * (`pauseForComposer`), not the reader's own Pause: such a composer's Send carries the read on
   * (`resumeComposerHeldRead`), where a hand-paused read stays held for its Resume tap (`#554`).
   */
  let composerHeldRead = false;
  /** `#3238`: the one intent, held before audio exists and across jumps and recovery. */
  const readerIntent = createReaderIntent();
  let leavingForTrail = false;
  /**
   * `#2864 vibe-talk-react-keeps-reading`. The owner, 2026-11-22: "React button is dying for me without any
   * explicit error message. It just does nothing and exits reading". At a read's natural end the strip went at
   * once and the list grew into its room, so a React pressed a moment late landed on whatever row stood there
   * now: a Thread button that left reading, or a row that read another message. And the owner, 2026-11-30: "I
   * plan to pass the react button but then the reader finishes on that messages before I manage to." So, for
   * this long after a message read heard to its end, the strip stays exactly where it was, React with it, and
   * React replies to that message's last words, Autoplay's next read or none. Long enough for a thumb already
   * on its way; short enough that the layout is back before the reader looks for it.
   */
  const READ_END_REACT_MS = 4000;
  /**
   * `#2864`. The most of a message React quotes where no row draws its words to hold (`heardFromCopy`): a
   * sentence or two, cut at a word, not the whole message again.
   */
  const REACT_QUOTE_MAX_CHARS = 280;
  /** `#2864`. The message read heard to its end while React still answers it: its last words, where they stood. */
  let readEndReact: { held: HeldSentence; anchor: { getBoundingClientRect(): DOMRect } | null; timer: ReturnType<typeof setTimeout> } | null = null;
  /** `#2864`. True while a read's natural end stops it (`endReadGoingOn`): that stop keeps `readEndReact`. */
  let readEnding = false;
  /** `#1587 autoplay-follow-scroll`: whether the reader's own scroll has paused following, and the port watched for it. */
  const followPause = createFollowPause();
  let followPort: HTMLElement | null = null;
  /** Where the follow's last scroll was headed, so its own scroll events are told from the reader's. */
  let followTargetTop: number | null = null;
  /** `#2527 read-start-follow-after-reader-scroll`: the reader's own scroll between Read and the read's start, and the port watched for it. */
  const startScroll = createStartScrollWatch();
  let startScrollPort: HTMLElement | null = null;

  /**
   * `#2527`: open the start window for a fresh read of `id`. The reader's hand on the list (a
   * wheel, a touch drag, a press on the scrollbar, a scroll key outside a text field) followed by
   * a scroll is the reader scrolling; a scroll with no hand before it is the page's own. Watched
   * on `#scroll-area`, once a port, as the follow's own scroll listener is.
   */
  function watchStartScroll(id: string): void {
    let area: HTMLElement | null = null;
    try { area = deps.el("scroll-area"); } catch (_error) { area = null; }
    if (area && startScrollPort !== area && typeof area.addEventListener === "function") {
      startScrollPort = area;
      const port = area;
      const hand = () => { startScroll.readerHand(); followPause.readerHand(); };
      port.addEventListener("wheel", hand, { passive: true, capture: true });
      port.addEventListener("touchmove", hand, { passive: true, capture: true });
      // The scrollbar is the port itself under the pointer; a row, a button or a chip is not.
      port.addEventListener("pointerdown", (event: Event) => { if (event.target === port) hand(); }, { passive: true, capture: true });
      port.addEventListener("keydown", (event: Event) => {
        const key = (event as KeyboardEvent).key;
        const target = event.target as HTMLElement | null;
        const typing = !!target && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName || ""));
        if (!typing && SCROLL_KEYS.has(key)) hand();
      }, { capture: true });
      port.addEventListener("scroll", () => startScroll.scrolled(), { passive: true });
    }
    startScroll.open(id);
  }

  /** The part of `area` a reader can see: its client box, less what floats over its foot. */
  function uncoveredPort(area: HTMLElement): { top: number; bottom: number } {
    const rect0 = area.getBoundingClientRect();
    // The client box, as the jump-to-reading centre is measured: the border box
    // would centre a few pixels off where scrollIntoView puts a row.
    const port = { top: rect0.top + (area.clientTop || 0), bottom: rect0.top + (area.clientTop || 0) + area.clientHeight };
    // `#1866 vibe-talk-read-follow-clears-reader-strip`: the reader strip and the reading
    // notice float over the list's foot, so a sentence kept in the port's band can still
    // stand under them (the desktop shots of #1856). They cover the port's bottom:
    // measured live at every follow, because the strip can be dragged and the notice
    // comes and goes.
    for (const coverId of ["read-steer", "status-line"]) {
      let cover: HTMLElement | null = null;
      try { cover = deps.el(coverId); } catch (_error) { cover = null; }
      if (!cover || cover.hidden || typeof cover.getBoundingClientRect !== "function") continue;
      const coverRect = cover.getBoundingClientRect();
      if (coverRect.height > 0 && coverRect.top < port.bottom && coverRect.bottom > port.top) {
        port.bottom = Math.min(port.bottom, coverRect.top);
      }
    }
    return port;
  }

  /**
   * Whether `row` is taller than the part of `area` a reader can see, between what floats over its
   * head and its foot. Measured by the list's whole height, a row that fits the list but not what the
   * strip leaves of it was centred, its first sentences above the screen while they were read.
   */
  function tallerThanSeen(row: Element, area: HTMLElement): boolean {
    if (!(area.clientHeight > 0) || typeof area.getBoundingClientRect !== "function") return false;
    const rect = row.getBoundingClientRect();
    const port = uncoveredPort(area);
    let top = port.top;
    try {
      const head = deps.floatingClearance ? deps.floatingClearance(area) : top;
      if (Number.isFinite(head)) top = Math.max(top, head);
    } catch (_error) { /* the raw port stands */ }
    return rect.bottom - rect.top > Math.max(0, port.bottom - top);
  }

  /**
   * `#1587 autoplay-follow-scroll`. Keep what is being read in the middle third of the
   * visible list: called as the sentence light advances and at every block boundary
   * (a new message under autoplay starts there). The port is `#scroll-area` as laid
   * out — docked Discuss ends it at the panel's top (`#1526`) — so its rect is the
   * band's port with no panel math. A scroll of the reader's own pauses following
   * until the highlight is back in the band or another read starts; the follow's own
   * scrolls never pause it, and a reader dragging or flicking is never fought
   * because only highlight advances scroll, never a timer.
   */
  function followReading(target: { getBoundingClientRect(): DOMRect } | null, centreDeadzonePx = 0, tall = false, explicit = false): boolean {
    const playing = nowPlaying;
    if (!playing || (playing.paused && !explicit) || !target || typeof target.getBoundingClientRect !== "function") return false;
    // `#1839` x `#1838`: while a composer holds the view the follow stands down with the
    // other scroll holders, so a resumed read never re-places its anchor over the box.
    // An explicit jump (`reader-huge-msg-scroll`) is the reader's own latest act.
    if (!explicit && deps.composerHeld && deps.composerHeld()) return false;
    let area: HTMLElement | null = null;
    try { area = deps.el("scroll-area"); } catch (_error) { area = null; }
    if (!area || typeof area.getBoundingClientRect !== "function") return false;
    if (followPort !== area) {
      followPort = area;
      if (typeof area.addEventListener === "function") {
        area.addEventListener("scroll", () => {
          if (!nowPlaying) return;
          // The follow's own scroll lands where it was headed; any other landing is the reader's.
          if (followTargetTop !== null && Math.abs(area.scrollTop - followTargetTop) <= 2) { followTargetTop = null; followPause.ownScrollLanded(); return; }
          followPause.noteScroll(nowPlaying.id);
        }, { passive: true });
      }
    }
    const port = uncoveredPort(area);
    // `reader-huge-msg-scroll`: a tall target aligns to the head of the visible
    // area, below the header, the floating glass and any banner (`#2721`'s
    // clearance), never to the list's raw top under them. A fitting row's band
    // keeps the port as it stood.
    if (tall && deps.floatingClearance) {
      try {
        const head = deps.floatingClearance(area);
        if (Number.isFinite(head)) port.top = Math.max(port.top, head);
      } catch (_error) { /* the raw port stands */ }
    }
    if (port.bottom <= port.top) return false;
    const band = followBand(port.top, port.bottom);
    const rect = target.getBoundingClientRect();
    if (rect.bottom <= rect.top && rect.right <= rect.left) return false;
    // `reader-huge-msg-scroll`: a target in a row taller than the port (the row
    // itself, or its lit sentence) follows by the tall rule — top-aligned at the
    // start, then downward steps — never by centring, which lands a huge row on
    // its middle. Its band for the pause rule is the whole port. The caller says
    // tall, by `#2721`'s measure (the list's client height): a row that fits the
    // list but not the strip-cut port still centres, as it always did.
    const tallTarget = tall;
    const targetInBand = tallTarget
      ? inTallPort(rect.top, rect.bottom, port.top, port.bottom)
      : inFollowBand(rect.top, rect.bottom, band);
    if (followPause.paused(playing.id, targetInBand)) return false;
    const delta = tallTarget
      ? tallFollowDelta(rect.top, rect.bottom, port.top, port.bottom)
      : followDelta(rect.top, rect.bottom, band);
    if (delta === 0) return true;
    // Near enough to centre already (a jump just centred this row, #837): leave it
    // exactly where that act put it rather than re-centring by a few pixels. A tall
    // target is never left a few pixels short of its alignment: its delta is 0
    // only when it already stands where the tall rule puts it.
    if (!tallTarget && centreDeadzonePx > 0 && Math.abs(delta) <= centreDeadzonePx && rect.top >= port.top && rect.bottom <= port.bottom) return true;
    followPause.noteOwnScroll();
    // The stylesheet's word on motion, as the column glide reads it (`--column-glide`
    // on #screen-main): "auto" for a reduced-motion reader, smooth otherwise. The
    // script never asks the media query itself.
    let glide = "";
    try {
      const main = deps.el("screen-main");
      const style = typeof getComputedStyle === "function" && main ? getComputedStyle(main) : null;
      glide = style ? String(style.getPropertyValue("--column-glide")).trim() : "";
    } catch (_error) { glide = ""; }
    const behavior = followBehavior(glide === "auto");
    followTargetTop = area.scrollTop + delta;
    if (typeof area.scrollBy === "function") area.scrollBy({ top: delta, behavior });
    else area.scrollTop += delta;
    return true;
  }

  function sentenceHighlightSupported() {
    return typeof CSS !== "undefined" && CSS !== null && Boolean(CSS.highlights) &&
      typeof Highlight === "function" && typeof document.createRange === "function";
  }

  /**
   * The block of `segment` arrived whole: learn how fast this voice says a character. Only from a
   * block long enough to say something about it.
   */
  function learnSpeakingRate(player: ReadPlayer, segment: SpeechSegment, blocks: (readonly PreparedBlock[] | null)[]) {
    if (!player || typeof player.timeline !== "function" || !segment || segment.block === null) return;
    const listed = blocks[segment.part] && blocks[segment.part]![segment.block!]!;
    const chars = listed && Number(listed.chars);
    const timeline = player.timeline();
    if (!chars || chars < 40 || !timeline.finished || timeline.startsAt === null) return;
    const speech = speechPosition(timeline, timeline.endsAt, 0).length;
    if (!(speech > 0)) return;
    const key = speakingRateKey();
    const before = learnedRate !== null && learnedRate.key === key ? learnedRate : null;
    const weighed = Math.min(before ? before.chars : 0, 1000);
    learnedRate = { key, chars: weighed + chars,
      secondsPerChar: ((before ? before.secondsPerChar * weighed : 0) + speech) / (weighed + chars) };
  }

  /**
   * The text `element` shows, as `{text, place}`: its text nodes in order, a line break as a line end,
   * and `place(offset)`, where an offset into that text is as `[text node, offset]`. The text of a
   * nested list is not the element's own.
   */
  function shownTextOf(element: Element) {
    const nodes: { node: Node; at: number }[] = [];
    let text = "";
    const walk = (node: Node) => {
      for (const kid of node.childNodes || []) {
        if (kid.nodeType === 3) {
          nodes.push({ node: kid, at: text.length });
          text += kid.textContent;
          continue;
        }
        const tag = String((kid as Element).tagName || "").toLowerCase();
        if (tag === "ul" || tag === "ol") continue;
        // `#486 read-aloud-pieces`: a typed bullet begins a line, and a drawn line break ends one.
        if (tag === "br") {
          text += "\n";
          continue;
        }
        walk(kid);
      }
    };
    walk(element);
    const place = (offset: number): Position => {
      let piece = nodes[0]!;
      for (const candidate of nodes) {
        if (candidate.at > offset) break;
        piece = candidate;
      }
      return [piece!.node, Math.max(0, Math.min(offset - piece!.at, piece!.node.textContent!.length))];
    };
    return { text, place };
  }

  // `sentenceEnds` (src/render.rs `sentence_ranges`) is in web/src/core/speech/ (`#624
  // voice-page-modularity`).

  /**
   * The sentences `element` shows, in order, each as `{from, to, length}`: where it begins and ends as
   * `[text node, offset]`, and how many characters it is. `#486 read-aloud-pieces`: with `within`, only
   * the sentences of that stretch of its text (`shownTextOf`), as `{start, end}`, cut at its edges.
   *
   * @param {Element} element
   * @param {{start: number, end: number} | null} [within]
   */
  function sentencesOf(element: Element, within: { start: number; end: number } | null = null) {
    const { text, place } = shownTextOf(element);
    if (text === "") return [];
    const found: Sentence[] = [];
    let start = within ? within.start : 0;
    for (const end of sentenceEnds(text, start, within ? within.end : text.length)) {
      while (start < end && /\s/.test(text[start]!)) start += 1;
      let last = end;
      while (last > start && /\s/.test(text[last - 1]!)) last -= 1;
      if (last > start) found.push({ from: place(start), to: place(last), length: spokenSentenceLength(text.slice(start, last)) });
      start = end;
    }
    return found;
  }

  // --- reading a block in pieces: `#486 read-aloud-pieces` ------------------------------------------
  //
  // The owner, 2026-10-23, of a message whose bullets were typed "•" lines in one paragraph: why was it
  // not cut into pieces the controller can step through, with a most size in words, cut at paragraphs
  // and list items first, at sentences next, and evenly by words only as a last resort? So a drawn
  // block is read in pieces, by the rule src/render.rs `read_pieces` cuts the text it was drawn from
  // with (both held to tests/fixtures/read_aloud_pieces.json): a line beginning with a bullet glyph is
  // a piece of its own and the lines between are one; a piece of more than `READ_PIECE_WORDS` words is
  // cut at sentence ends; only one sentence longer than that is cut into equal runs of words. The block
  // stays lit while its pieces are read, and the sentence light keeps inside the piece being read.
  //
  // `read-chunk-balance`: the sentences of a paragraph are cut into BALANCED pieces, against the
  // balance metric (`pieceSkewPasses`), and a message that is one paragraph is cut finer. See
  // src/render.rs, whose section note says why; `balanceSentences` is its `balance_sentences`.

  // The piece math (`READ_PIECE_WORDS`, `readPieces`, `balanceSentences`, `pieceSkewPasses`,
  // `evenRuns`) is a module now: web/src/core/speech/ (`#624 voice-page-modularity`).

  /**
   * Piece `block.piece` of the drawn block `block` as `{start, end}` in its shown text, when the page
   * cuts that block into as many pieces as the server read it in; else null.
   *
   * @param {{element: Element, piece: number, pieces: number, alone?: boolean}} block
   */
  function readPieceOf(block: DrawnBlock) {
    if (block.pieces < 2) return null;
    const pieces = readPieces(shownTextOf(block.element).text, block.alone === true);
    return pieces.length === block.pieces ? pieces[block.piece] || null : null;
  }

  /**
   * `#847 read-aloud-table-rows`. A table is read a row at a time, each cell a sentence of its own labelled
   * with its column's header (src/speakable.rs `say_table`, a piece per row: `table_row_sources`): piece k is
   * the k-th row under the header, or the header itself in a table of nothing else. Its sentences are that
   * row's cells, in order, each as long as what is said of it ("Status: open."), so the light steps cell by
   * cell with the voice, never ahead of it and skipping none. Null for any other block, or where the rows
   * drawn are not as many as the pieces read.
   */
  function tableRowCells(block: DrawnBlock): Sentence[] | null {
    const read = tableReadRow(block);
    if (!read) return null;
    const { row, heads: labels } = read;
    const found: Sentence[] = [];
    tableCellsOf(row).forEach((cell, at) => {
      const { text, place } = shownTextOf(cell);
      let start = 0;
      while (start < text.length && /\s/.test(text[start]!)) start += 1;
      let end = text.length;
      while (end > start && /\s/.test(text[end - 1]!)) end -= 1;
      // An empty cell is not said, and not lit.
      if (end <= start) return;
      const label = labels[at] || "";
      found.push({ from: place(start), to: place(end), length: (label ? label.length + 2 : 0) + end - start + 1 });
    });
    return found;
  }

  /** A table row's cells, `td` and `th`, in order. */
  function tableCellsOf(tr: Element) {
    return [...(tr.children || [])].filter((cell) => ["td", "th"].includes(String(cell.tagName || "").toLowerCase()));
  }

  /**
   * The drawn row a table's piece reads (`tableRowCells`), with its column headers' words as the labels (none
   * where the table is only its header); null for any other block, or where the rows drawn are not as many as
   * the pieces read.
   */
  function tableReadRow(block: DrawnBlock): { row: Element; heads: string[] } | null {
    if (block.kind !== "table") return null;
    const tagOf = (node: Element) => String(node.tagName || "").toLowerCase();
    const rows: Element[] = [];
    const walk = (node: Element) => {
      for (const kid of node.children || []) {
        const tag = tagOf(kid);
        if (tag === "tr") rows.push(kid);
        else if (tag === "thead" || tag === "tbody" || tag === "tfoot") walk(kid);
      }
    };
    walk(block.element);
    const header = rows[0];
    if (!header) return null;
    const body = rows.slice(1);
    const read = body.length > 0 ? body : [header];
    if (read.length !== block.pieces) return null;
    const row = read[block.piece];
    if (!row) return null;
    const heads = body.length > 0 ? tableCellsOf(header).map((cell) => wordsOf(shownTextOf(cell).text)) : [];
    return { row, heads };
  }

  /** Take the sentence light off, and stop looking for the next one. */
  function clearReadingSentence() {
    if (sentenceTimer !== null) clearTimeout(sentenceTimer);
    sentenceTimer = null;
    litSentence = "";
    litSentenceText = "";
    litSentenceRange = null;
    if (sentenceHighlightSupported()) CSS.highlights.delete(SENTENCE_HIGHLIGHT);
  }

  /** Light the sentence being said in the block being read, and look again shortly. */
  /**
   * The rows drawn for a read of `parts`' `segment`, the rows the reader can see first, each with the sentences
   * it cuts the segment's block into. `#540 read-aloud-desktop`: in every row drawn for the read (the
   * thread list's, the right column's), not only the left column's list; a row drawn from part of the
   * message (a split card's rest) may cut it into other sentences. Shared by `showReadingSentence` and
   * `relightHeldSentence` (`#2534`), so a held light is found again exactly as it was lit.
   */
  function litRowsFor(parts: readonly string[], segment: SpeechSegment) {
    return readingRowsOf(parts[segment.part] ?? parts[0] ?? "")
      .sort((one, other) => Number(rowSeen(other)) - Number(rowSeen(one))).map((row) => {
      const drawn = preparedBlocksOfRead(row, parts, segment.part);
      const block = drawn ? drawn[segment.block!]! : null;
      // `#486 read-aloud-pieces`. A piece of the block lights its own sentences, or itself whole when it
      // is one; where the page cuts the block otherwise, every sentence of the block. `#847
      // read-aloud-table-rows`: a table's piece is a row, whose sentences are its cells.
      const cells = block ? tableRowCells(block) : null;
      // A table whose rows the page cannot match lights nothing inside it: no run of its words cut as prose,
      // and not its sentences, which run across every row while the voice says one.
      const table = block !== null && block !== undefined && block.kind === "table";
      const piece = block && !table ? readPieceOf(block) : null;
      const sentences = cells || (table ? [] : block ? sentencesOf(block.element, piece) : []);
      return block ? { piece, row: cells !== null, sentences } : null;
    }).filter((one) => one !== null && one!.sentences.length > 0);
  }

  /**
   * `#2534 read-pause-held-sentence-moves`. A held read's light is set once, at the pause:
   * `holdReadingSentence` stops the sentence timer, so `showReadingSentence` (which lights a row
   * drawn again) does not run while the read is held. A render that takes the held row out of the
   * list and puts it back, or draws it again (a reply box opening, a Send, a poll), collapses the
   * light's live Range, and the held sentence went dark until Resume (owner-visible: pause, reply,
   * and the light is gone). While a read is held this watches the page and, after each change, lights
   * the held sentence again where its Range has collapsed or left the document: the same words, found
   * in the row as drawn now, never a sentence further on, and no scroll (`#2527`). Nothing is lit
   * where nothing is held; the watch ends itself once the hold has.
   */
  let heldLightWatch: MutationObserver | null = null;

  function watchHeldLight(): void {
    if (typeof MutationObserver !== "function" || typeof document === "undefined" || !document.body) return;
    if (heldLightWatch === null) heldLightWatch = new MutationObserver(() => relightHeldSentence());
    heldLightWatch.observe(document.body, { childList: true, subtree: true });
  }

  function relightHeldSentence(): void {
    const playing = nowPlaying;
    const held = heldSentence;
    if (playing === null || !playing.paused || held === null) {
      if (heldLightWatch !== null) heldLightWatch.disconnect();
      return;
    }
    if (!sentenceHighlightSupported() || litSentence === "" || held.text === "") return;
    const range = litSentenceRange;
    if (range && !range.collapsed && range.startContainer.isConnected && range.endContainer.isConnected) return;
    const segment = playing.segments ? playing.segments[playing.segment || 0] : null;
    if (!segment || segment.block === null) return;
    const rows = litRowsFor(playing.parts, segment);
    const ranges: Range[] = [];
    for (const one of rows) {
      for (const sentence of one!.sentences) {
        const candidate = document.createRange();
        candidate.setStart(sentence.from[0]!, sentence.from[1]!);
        candidate.setEnd(sentence.to[0]!, sentence.to[1]!);
        if (wordsOf(candidate.toString()) === held.text) {
          ranges.push(candidate);
          break;
        }
      }
    }
    if (ranges.length === 0) return;
    CSS.highlights.set(SENTENCE_HIGHLIGHT, new Highlight(...ranges));
    litSentenceNodes = rows.map((one) => one!.sentences[0]!.from[0]!);
    litSentenceRange = ranges[0]!;
    litSentenceText = wordsOf(ranges[0]!.toString());
  }

  /**
   * `#3505 reader-exact-resume`. Put `playing` in the block the audio clock has actually
   * reached (`dueSegment`), painting the boundary where `paint`. Blocks are scheduled well
   * ahead and a timer announces each one, so on a loaded phone the segment a timer last named
   * can still be the paragraph the voice has left; the clock, and the route's latency, are
   * the fact. A capture doesn't paint, because a view being left shouldn't be scrolled by a
   * follow on its way out.
   */
  /**
   * `#3505 reader-exact-resume`. Now at the speaker, on the audio clock: its raw time less the
   * route's output latency, which on a Bluetooth headset is 150–300 ms of audio already
   * rendered and not yet heard. `dueSegment` and the player's own `playing` announcement have
   * always judged the paragraph this way; the sentence light and the heard time read the raw
   * clock, so a snapshot could store a sentence from one clock beside heard milliseconds from
   * the other, and a resume dropped a word or so nobody had heard. Every "where is the voice"
   * question asks this one now.
   */
  function speakerNow(): number {
    return readAloudContext === null ? 0
      : readAloudContext.currentTime - (readAloudContext.outputLatency || 0);
  }

  function syncDueSegment(playing: Playing, paint = false): number {
    const standing = typeof playing.segment === "number" ? playing.segment : 0;
    if (!playing.segments || !playing.players || readAloudContext === null) return standing;
    const timelines = playing.players.map((player) =>
      player && typeof player.timeline === "function" ? player.timeline() : null);
    const due = Math.min(
      dueSegment(timelines, readAloudContext.currentTime, readAloudContext.outputLatency || 0, standing),
      playing.segments.length - 1);
    if (due !== standing) {
      playing.segment = due;
      // What a pause kept belonged to the paragraph the voice has left.
      playing.heardMs = 0;
      playing.heardDone = false;
      playing.sentence = null;
      if (paint && nowPlaying === playing) showReadingPosition();
    }
    return due;
  }

  /**
   * The sentence the voice is in inside `playing`'s current block, with the rows that draw
   * it, or null where no sentence stands to be lit: a block of one sentence, a table the page
   * can't match, or audio that hasn't arrived. Shared by the light and by the capture
   * (`#3505`), so the place written down is the sentence the reader could see lit.
   */
  function sentenceAt(playing: Playing) {
    const segment = playing.segments ? playing.segments[playing.segment!] : undefined;
    if (!segment || segment.block === null || !playing.players) return null;
    const player = playing.players[playing.segment!];
    // `#540 read-aloud-desktop`. In every row drawn for the read — the thread list's, the right column's —
    // not only the left column's list: the same sentence of the same block in each.
    // The rows the reader can see first: the sentence is timed from the first, and a row drawn from
    // part of the message (a split card's rest) may cut it into other sentences.
    const lit = litRowsFor(playing.parts, segment);
    const timeline = player && typeof player.timeline === "function" ? player.timeline() : null;
    const piece = lit.length > 0 ? lit[0]!.piece : null;
    const row = lit.length > 0 && lit[0]!.row;
    const sentences = lit.length > 0 ? lit[0]!.sentences : [];
    if ((sentences.length < 2 && !piece && !row) || sentences.length < 1 || !timeline || timeline.startsAt === null ||
        readAloudContext === null) return null;
    const listed = playing.blocks![segment.part] && playing.blocks![segment.part]![segment.block!]!;
    const chars = Number(listed && listed.chars) || sentences.reduce((sum, one) => sum + one.length, 0);
    // `#3509 elevenlabs-marker-drift`: the audio-position cursor, inside
    // the one look the light and the capture share (`#3505
    // reader-exact-resume`), so the place written down is the sentence
    // the reader could see lit. The clock comes from `speakerNow()` —
    // output latency out exactly once, since subtracting it here as well
    // would put the marker a Bluetooth route behind the voice. Inside
    // the block, a boundary takes the pause the voice left near its
    // character share and keeps the share where none stands
    // (`sentenceAtAudioPosition`); the position under it is still speech
    // alone, resynced to what has arrived in either direction (`#3238`).
    const index = sentenceAtAudioPosition(timeline, speakerNow(),
      chars * speakingPerChar(), sentences.map((one) => one.length));
    return { segment, lit, sentences, index };
  }

  /** Light sentence `index` of `segment` in every row that draws it, following it where `follow`. */
  function lightSentence(playing: Playing, segment: SpeechSegment,
      lit: ReturnType<typeof litRowsFor>, sentences: Sentence[], index: number, follow: boolean): void {
    if (!sentenceHighlightSupported() || index < 0 || index >= sentences.length) return;
    // The rows lit, by their first sentence's text node: a row the poll drew again is lit again.
    const key = `${playing.id} ${segment.part} ${segment.block} ${index}`;
    if (key === litSentence && lit.every((one) => litSentenceNodes.includes(one!.sentences[0]!.from[0]!))) return;
    const ranges = lit.filter((one) => one!.sentences.length === sentences.length).map((one) => {
      const range = document.createRange();
      const { from, to } = one!.sentences[index]!;
      range.setStart(from[0]!, from[1]!);
      range.setEnd(to[0]!, to[1]!);
      return range;
    });
    if (ranges.length === 0) return;
    CSS.highlights.set(SENTENCE_HIGHLIGHT, new Highlight(...ranges));
    litSentence = key;
    litSentenceNodes = lit.map((one) => one!.sentences[0]!.from[0]!);
    litSentenceRange = ranges[0] || null;
    litSentenceText = litSentenceRange ? wordsOf(litSentenceRange.toString()) : "";
    if (!follow) return;
    // `#1588`: follow the row while it fits the port (a jump centres the row, #837, and
    // centring its first sentence would pull it off centre); only a row taller than
    // the port is followed by its sentence, which drifts down inside it — by the tall
    // rule (`reader-huge-msg-scroll`): top-aligned, then downward steps, so a shorter
    // sentence after a taller one never yanks the list back up.
    const followRow = readingRowsOf(playing.id)[0] || null;
    if (followRow && litSentenceRange) {
      let area: HTMLElement | null = null;
      try { area = deps.el("scroll-area"); } catch (_error) { area = null; }
      const tallRow = area !== null && tallerThanSeen(followRow, area);
      followReading(tallRow ? litSentenceRange : followRow, 24, tallRow);
    }
  }

  function showReadingSentence() {
    if (!sentenceHighlightSupported()) return;
    if (sentenceTimer !== null) clearTimeout(sentenceTimer);
    sentenceTimer = null;
    const playing = nowPlaying;
    // No players, no timeline to time a sentence by (a device-voice document, `#1039`): stay dark.
    if (playing === null || !playing.segments || !playing.players) {
      clearReadingSentence();
      return;
    }
    sentenceTimer = setTimeout(showReadingSentence, SENTENCE_STEP_MS);
    // `#3505`: the clock names the paragraph before the light or the kept place asks which
    // sentence is in it, and the place is written as the voice moves — a page a phone
    // reclaims without a last moment still reopens within a sentence of where it was taken.
    // A read of one block ticks for the place alone; it lights no sentence, as before.
    syncDueSegment(playing, true);
    saveReaderPlace();
    if (playing.segments!.length < 2) return;
    const found = sentenceAt(playing);
    if (found === null) {
      if (litSentence !== "") CSS.highlights.delete(SENTENCE_HIGHLIGHT);
      litSentence = "";
      litSentenceText = "";
      litSentenceRange = null;
      return;
    }
    lightSentence(playing, found.segment, found.lit, found.sentences, found.index, true);
  }

  /** Text as it reads: each run of spaces one, the ends trimmed. */
  function wordsOf(text: string) {
    return text.replace(/\s+/g, " ").trim();
  }

  /** `element`'s box on screen, or null where it has none. */
  function boxOf(element: { getBoundingClientRect(): DOMRect } | null): ScreenBox | null {
    if (!element) return null;
    const rect = element.getBoundingClientRect();
    return { top: Number(rect.top) || 0, bottom: Number(rect.bottom) || 0, left: Number(rect.left) || 0, right: Number(rect.right) || 0 };
  }

  /**
   * `#821 voice-page-read-aloud-react`. The words being heard in `playing` now, and where: the sentence lit,
   * after one last look at the instant of the pause; where none is lit, the sentence the device voice is
   * saying (it says one at a time); else (one block, a browser without highlights) the piece of the block
   * being read, or the block, or the message's words. Null where the read draws nothing to hold.
   */
  function sentenceHeardNow(playing: Playing): { held: HeldSentence; anchor: { getBoundingClientRect(): DOMRect } | null } | null {
    // `#1039 documents-read-parity`: a document draws no row to hold words from, so a pause of one
    // holds nothing and React has nothing of it to reply to.
    if (playing.kind === "document") return null;
    showReadingSentence();
    const segment = playing.segments ? playing.segments[playing.segment || 0] : null;
    // The message the words are in: a row of several reads them one part at a time, each its message's.
    const id = segment && Array.isArray(playing.parts) && playing.parts[segment.part] ? String(playing.parts[segment.part]) : playing.id;
    const holding = (text: string, anchor: { getBoundingClientRect(): DOMRect } | null) =>
      ({ held: { id, text, box: boxOf(anchor) }, anchor });
    if (litSentenceText !== "") return holding(litSentenceText, litSentenceRange);
    const row = readingRowsOf(playing.id).sort((one, other) => Number(rowSeen(other)) - Number(rowSeen(one)))[0];
    if (!row) return null;
    const spoken = playing.utterance && typeof playing.utterance.text === "string" ? wordsOf(playing.utterance.text) : "";
    if (spoken !== "") return holding(spoken, childByClass(row, "body"));
    const drawn = segment && segment.block !== null ? preparedBlocksOfRead(row, playing.parts, segment.part) : null;
    const block = drawn && segment ? drawn[segment.block!] : null;
    if (block) {
      // `#847 read-aloud-table-rows`. A table's piece is its row, its cells with their headers as said.
      const read = tableReadRow(block);
      if (read) {
        const text = tableCellsOf(read.row).map((cell, at) => {
          const words = wordsOf(shownTextOf(cell).text);
          return words === "" ? "" : read.heads[at] ? `${read.heads[at]}: ${words}` : words;
        }).filter((said) => said !== "").join(", ");
        if (text !== "") return holding(text, read.row);
      }
      const piece = block.kind === "table" ? null : readPieceOf(block);
      const shown = shownTextOf(block.element).text;
      const text = wordsOf(piece ? shown.slice(piece.start, piece.end) : shown);
      if (text !== "") return holding(text, block.element);
    }
    const body = childByClass(row, "body") as HTMLElement | null;
    // As drawn, a line between paragraphs, not their text run together.
    const text = body ? wordsOf(String(body.innerText || body.textContent || "")) : "";
    return text !== "" ? holding(text, body) : null;
  }

  /**
   * `#821 voice-page-read-aloud-react`. The pause has held: the light stays on the sentence heard, which
   * nothing looks for again until the read carries on (a voice whose pause empties its engine would
   * otherwise take the light off), and what it held is what React replies to.
   */
  function holdReadingSentence(heard: { held: HeldSentence; anchor: { getBoundingClientRect(): DOMRect } | null } | null) {
    if (sentenceTimer !== null) clearTimeout(sentenceTimer);
    sentenceTimer = null;
    heldSentence = heard ? heard.held : null;
    heldAnchor = heard ? heard.anchor : null;
    // `#2534`: a render while held must not put the held light out.
    if (heldSentence !== null && litSentence !== "") watchHeldLight();
  }

  /**
   * `#821 voice-page-read-aloud-react`. Whether a read of one block draws React alone, with no arrows to steer:
   * `#828 voice-page-read-nav-center`, while it plays or is held (where the pause held nothing, React is there
   * and cannot be pressed).
   */
  function reactAlone() {
    return readingPosition() === "" && nowPlaying !== null;
  }

  /**
   * `#821 voice-page-read-aloud-react`. React, pressed: a quoted reply on the words the pause held. `#828
   * voice-page-read-nav-center`: pressed while the read plays, it pauses the read first, which holds the
   * sentence being heard, and replies to that at once.
   */
  /** The model block `playing`'s current segment is of, or null where it names none. */
  function modelBlockOfPlaying(playing: Playing): number | null {
    if (!playing.document || !playing.segments || playing.segment === undefined) return null;
    const segment = playing.segments[playing.segment] as SpeechSegment | undefined;
    if (!segment || segment.block === null) return null;
    const kinds = playing.document.kinds;
    if (!kinds || kinds.length === 0) return segment.block;
    const listed = playing.blocks && playing.blocks[segment.part] ? playing.blocks[segment.part]! : null;
    if (!listed) return kinds.length === 1 ? 0 : segment.block;
    // `#2266`: the one listed->model mapping (core/speech), shared with seeking.
    return documentModelBlockForListed(listed, kinds, segment.block);
  }

  /** The caller's block-model index of the current document segment, as `showDocumentBlock` reports it. */
  function documentModelBlock(): number {
    return nowPlaying === null ? 0 : (modelBlockOfPlaying(nowPlaying) ?? 0);
  }

  /**
   * `#2266` step D: which spoken piece of a model block holds char
   * `offset` of its text, by the shared piece rule the server cuts by
   * (clamped inside the block, so a drawn/model text drift still lands
   * in the right block).
   */
  function pieceOfOffset(text: string, offset: number): number {
    const pieces = readPieces(text);
    for (let at = 0; at < pieces.length; at += 1) {
      if (offset < pieces[at]!.end) return at;
    }
    return Math.max(0, pieces.length - 1);
  }

  /** A document seek's piece: its own, or its offset's piece in the block's text. */
  function fromPiece(from: ReadFrom, texts: readonly string[]): number {
    if (from.piece !== undefined) return from.piece;
    if (from.offset !== undefined && from.block !== null) {
      return pieceOfOffset(texts[from.block] ?? "", from.offset);
    }
    return 0;
  }

  /** `#2266`: the segment a seek to model block `modelBlock` starts at in `playing`, or -1. */
  function segmentOfModelBlock(playing: Playing, modelBlock: number, piece = 0): number {
    if (!playing.document || !playing.segments || playing.segments.length === 0) return -1;
    const current = playing.segments[playing.segment ?? 0] as SpeechSegment | undefined;
    const part = current ? current.part : 0;
    const listed = playing.blocks && playing.blocks[part] ? playing.blocks[part]! : null;
    if (!listed) return -1;
    const target = documentListedBlockForModel(listed, playing.document.kinds, modelBlock, piece);
    if (target === -1) return -1;
    return playing.segments.findIndex((segment) =>
      segment.part === part && (segment.block === null || segment.block >= target));
  }

  /**
   * `#2266`: where each section of a read begins, as segment indices. A
   * document whose caller cut sections steps by that one tree (the same
   * starts its navigator's top row shows); anything else keeps the flat
   * heading rule (`readSectionStarts`).
   */
  function sectionStartsOf(playing: Playing): number[] {
    if (playing.kind === "document" && playing.document?.sections?.length && playing.segments) {
      const starts: number[] = [];
      for (const start of playing.document.sections) {
        const segment = segmentOfModelBlock(playing, start);
        if (segment !== -1 && !starts.includes(segment)) starts.push(segment);
      }
      starts.sort((a, b) => a - b);
      if (starts.length > 0) {
        if (starts[0] !== 0) starts.unshift(0);
        return starts;
      }
    }
    return readSectionStarts(playing as Playing & { segments: SpeechSegment[] });
  }

  /**
   * `#821 voice-page-read-aloud-react`. React, pressed: a quoted reply on the words heard. `#828
   * voice-page-read-nav-center`: pressed while the read plays, it holds the read first, on the sentence being
   * heard, and replies to that at once.
   *
   * `#2864 vibe-talk-react-keeps-reading`: every press ends in one of two ways. The reply opens on the words
   * heard, the read held behind it (`#1967`: its Send carries the read on); or React says why not in words, in
   * the page's error panel, and the read is left exactly as it was: never held for nothing, never stopped.
   * So React finds its words BEFORE it holds anything: the pause's own, else the sentence or block being
   * heard, else (no row draws the message) the device voice's words or the message as the page holds it.
   * Through its moment after a message read heard to its end (`readEndReact`) it answers that message, even
   * where Autoplay's next read has begun, which it holds as a reply composer would.
   */
  function reactToHeldSentence() {
    const after = readEndReact;
    if (after !== null) {
      // The moment is spent: the strip goes now where nothing plays, before the box is placed on the layout left.
      endReadEndReact(true);
      if (deps.sentenceRowShown && !deps.sentenceRowShown(after.held.id)) {
        // Folded away or not drawn: brought back first; the box's focus holds whatever plays (`pauseForComposer`).
        sayReactProblem(deps.openSentenceReply(after.held.id, after.held.text, null));
        return;
      }
      if (nowPlaying !== null && !readingPaused() && !pauseForComposer()) {
        sayReactProblem("React could not hold the next read, so it opened no reply over it: pause it, then press React.");
        return;
      }
      const box = after.anchor ? boxOf(after.anchor) : null;
      sayReactProblem(deps.openSentenceReply(after.held.id, after.held.text, box && box.bottom > box.top ? box : after.held.box));
      return;
    }
    const playing = nowPlaying;
    if (playing === null) {
      sayReactProblem("React has nothing to reply to: no message is being read.");
      return;
    }
    // `#2006`: a document read Reacts on its lit block, through its surface.
    if (playing.kind === "document") {
      if (!playing.document?.onReact) return;
      const wasHeld = readingPaused();
      const block = documentModelBlock();
      const text = playing.document.texts[block] ?? playing.document.texts[0] ?? "";
      const answer = playing.document.onReact(block, text);
      if (typeof answer === "string") {
        sayReactProblem(answer);
        return;
      }
      // The reply is open: the read is held behind it as React has always held it (`#2006`), its own hold
      // and not the box's, so a Send leaves it held (where the box's focus claimed it first, it is given back).
      if (!wasHeld) {
        if (!readingPaused()) pauseReading();
        composerHeldRead = false;
      }
      return;
    }
    const heard = readingPaused() && heldSentence !== null
      ? { held: heldSentence, anchor: heldAnchor }
      : sentenceHeardNow(playing) ?? heardFromCopy(playing);
    if (heard === null) {
      sayReactProblem("React has nothing to quote: none of this message's words are on the page.");
      return;
    }
    const shown = deps.sentenceRowShown ? deps.sentenceRowShown(heard.held.id) : true;
    if (!shown) {
      // Brought back first, the read playing on meanwhile; the box's focus holds it (`pauseForComposer`).
      sayReactProblem(deps.openSentenceReply(heard.held.id, heard.held.text, null));
      return;
    }
    let words = heard;
    if (!readingPaused()) {
      if (!pauseForComposer()) {
        sayReactProblem("React could not hold this read, so it opened no reply over it: pause it, then press React.");
        return;
      }
      // The pause took the words at the instant it held; they are the press's own.
      if (heldSentence !== null) words = { held: heldSentence, anchor: heldAnchor };
    }
    // Where the words stand now: the list may have moved since the pause.
    const box = words.anchor ? boxOf(words.anchor) : null;
    sayReactProblem(deps.openSentenceReply(words.held.id, words.held.text, box && box.bottom > box.top ? box : words.held.box));
  }

  /** `#2864`. Say in words why React opened no reply, where it said so (a promise: once it knows). */
  function sayReactProblem(problem: unknown) {
    void Promise.resolve(problem).then((said) => {
      if (typeof said === "string" && said !== "") deps.showError(said);
    }, () => deps.showError("React could not open a reply."));
  }

  /** "2 of 5" for a read of several parts; "" for a read of one, or none. */
  function readingPosition() {
    // `#2058`: while a jump's speech is still in flight the painted position speaks.
    if (nowPlaying === null) {
      if (jumpPaint === null || jumpPaint.segments.length < 2) return "";
      // `#2266`: a document counts its model blocks, painted or playing.
      const doc = jumpPaint.document;
      if (doc?.kinds?.length) {
        if (doc.kinds.length < 2) return "";
        const segment = jumpPaint.segments[jumpPaint.segment] as SpeechSegment | undefined;
        const listed = segment && jumpPaint.blocks && jumpPaint.blocks[segment.part]
          ? jumpPaint.blocks[segment.part]! : null;
        const model = segment && segment.block !== null && listed
          ? documentModelBlockForListed(listed, doc.kinds, segment.block) : 0;
        return `${model + 1} of ${doc.kinds.length}`;
      }
      return `${jumpPaint.segment + 1} of ${jumpPaint.segments.length}`;
    }
    // `#2266`: a document's count, its chunk row and its light agree:
    // model blocks, not spoken pieces.
    if (nowPlaying.kind === "document" && nowPlaying.document?.kinds?.length) {
      const kinds = nowPlaying.document.kinds;
      return kinds.length < 2 ? "" : `${documentModelBlock() + 1} of ${kinds.length}`;
    }
    if (!nowPlaying!.segments || nowPlaying!.segments!.length < 2) return "";
    return `${nowPlaying!.segment! + 1} of ${nowPlaying!.segments!.length}`;
  }

  /** What the author line of the row being read says: "reading", or "reading 2 of 5". */
  function readingLabel() {
    const position = readingPosition();
    return position ? `reading ${position}` : "reading";
  }

  /**
   * `#1330 doc-read-highlight`. Tell a document read's surface the block being read, as
   * `markReadingBlock` lights a message's: run where that runs — at a read's start and at
   * every block boundary (`showReadingPosition`) — so the document's light moves with the
   * voice by the same signal, on either transport. A message read, and a document read
   * whose surface asked for no report, are untouched.
   */
  function showDocumentBlock() {
    const playing = nowPlaying;
    // `#2058`: a document jump in flight reports its painted block at once.
    if (playing === null) {
      if (jumpPaint !== null && jumpPaint.document && jumpPaint.document.onReadingBlock) {
        const segment = jumpPaint.segments[jumpPaint.segment];
        if (segment && segment.block !== null) {
          // `#2266`: paint in the caller's model space, as below, never the raw listed index.
          const listed = jumpPaint.blocks && jumpPaint.blocks[segment.part] ? jumpPaint.blocks[segment.part]! : null;
          const model = listed
            ? documentModelBlockForListed(listed, jumpPaint.document.kinds, segment.block)
            : segment.block;
          jumpPaint.document.onReadingBlock(model, model);
        }
      }
      return;
    }
    if (playing.kind !== "document" || !playing.document || !playing.document.onReadingBlock) return;
    const tell = playing.document.onReadingBlock;
    const segment = playing.segments && playing.segment !== undefined ? playing.segments[playing.segment] : undefined;
    if (!segment || segment.block === null) {
      tell(null);
      return;
    }
    // `#1505 documents-read-controls-highlight-tap`: report in the caller's
    // block-model index space (`texts`/`kinds`), never the prepared list's
    // own. A cloud read's server blocks are aligned onto the model (its
    // pieces of one drawn block land on that block); where the two cuts
    // do not align, the server's drawn block is reported instead of
    // nothing (`#2004`: silence here read as a stop and killed the light,
    // the navigator and the tap gate under a playing voice). A
    // caller that cut no model (no `kinds`) is reported as it was.
    const payload = playing.document;
    const kinds = payload.kinds;
    if (!kinds || kinds.length === 0) {
      tell(segment.block, segment.block);
      return;
    }
    const listed = playing.blocks && playing.blocks[segment.part]
      ? playing.blocks[segment.part]! : null;
    if (!listed) {
      // `#2004 vibe-talk-read-highlight-missing`. A one-block document read
      // whole has no prepared list; its light is that one block, not silence.
      if (kinds.length === 1) tell(0, 0);
      else tell(null);
      return;
    }
    // `#2266`: the one listed->model mapping (core/speech), shared with
    // seeking. Where the cuts disagree it falls back to the server's drawn
    // block (`#2004`: an issue's front matter is the known case — the server
    // counts it, the drawn body does not), so a playing read keeps a light
    // and its navigator instead of reporting a stop that never happened.
    const model = documentModelBlockForListed(listed, kinds, segment.block);
    tell(model, model);
  }

  /**
   * Show where in its message the read is: the block lit, "reading 2 of 5" where the author was, and
   * the steering strip. Cheap, so it runs at every boundary rather than redrawing the lists.
   */
  function showReadingPosition() {
    // `#1330 doc-read-highlight`: a document read's surface is told at the same boundaries.
    showDocumentBlock();
    // `#540 read-aloud-desktop`: in every list a row of the read is drawn in, the cards' list included.
    for (const row of READABLE_LISTS.flatMap(listRows)) {
      // `#2058`: the painted jump target is the reading row while its voice is in flight.
      const readingId = nowPlaying !== null ? nowPlaying!.id : jumpPaint === null ? null : jumpPaint.id;
      const reading = readingId !== null && rowHoldsRead(row, readingId);
      if (!reading && row.getAttribute("data-reading-marked") === null) continue;
      // `#1587`: a new message or block brings its row into the band; the sentence
      // light refines from there. With no sentence light this is the only follow.
      // `#1856`: a row taller than the port is followed by its sentence, as in
      // `lightSentence` (`#1588`): centring the whole row at a block boundary pulled
      // the list back up over the sentence being read, the owner's yank in miniature.
      if (reading) {
        let portH = 0;
        try { portH = deps.el("scroll-area")?.clientHeight || 0; } catch (_error) { portH = 0; }
        const rowRect = row.getBoundingClientRect();
        if (portH > 0 && rowRect.bottom - rowRect.top > portH) {
          // `reader-huge-msg-scroll`: by its sentence, else its block; with neither,
          // no follow at all — the whole huge row would land on its top at every
          // boundary, having started there already.
          const target = litSentenceRange ?? currentReadingBlock(row);
          if (target) followReading(target, 24, true);
        } else {
          followReading(row, 24);
        }
      }
      markReadingBlock(row);
      const named = childByClass(row, "msg-author");
      if (named && reading && row.getAttribute("data-reading") === "true") named.textContent = readingLabel();
    }
    renderReadSteer();
  }

  /**
   * The steering strip, while a read of several parts is playing (`#537`: no Pause): since `#627
   * scrubber-thumb-arrows` the fat Previous and Next section, "k of n", the thin Previous and Next block.
   */
  function renderReadSteer() {
    const strip = deps.el("read-steer");
    if (!strip) return;
    const position = readingPosition();
    const wasHidden = strip.hidden;
    // `scrubber-full-width`. A jump that waits for its block has nothing playing, and the strip
    // stays up through the wait as it stood, as the bar keeps Pause and Stop (`#442`): on a phone it
    // is a row of the layout, and going and coming back would resize the list and put the bar's
    // second row and the chips back for the moment of every Next. So too through the wait before a
    // read cut off is tried again (`recoverRead`). `renderReadLayout` takes it away if either ends
    // without a block playing. (On a desk too: there it no longer blinks out on a Next.)
    // `#2864 vibe-talk-react-keeps-reading`: and through React's moment after a message read heard to its end.
    const held = position === "" && !wasHidden && (readJumpPending || readRecovering || readEndReact !== null);
    deps.readingMoved();
    // `#821 voice-page-read-aloud-react`. A read of one block draws React alone in its strip (`reactAlone`),
    // where a read of several has it beside the arrows.
    // `#828`: so too a strip of React alone held up through a wait (a read of one block cut off and tried again).
    const alone = reactAlone() || (held && strip.hasAttribute("data-react-only"));
    strip.hidden = position === "" && !held && !alone;
    strip.toggleAttribute("data-react-only", alone);
    renderReadTransport();
    if (!held) renderReadTimeline();
    if (alone && wasHidden) placeReadSteer();
    // The count of a read before it says nothing of this one.
    if (alone) deps.el("read-steer-count").textContent = "";
    if (position === "") return;
    deps.el("read-steer-count").textContent = position;
    // `#1035 read-next-finish`: Next stays offered on the last block, where pressing it finishes
    // the read through the natural-end path (`stepReading`); disabling it there stranded the
    // reader on the last block with the button, the media key and the arrow disagreeing.
    deps.el("read-next").disabled = false;
    // `#2058`: mid-jump the strip counts from the paint; the rebuilt read recounts on arrival.
    // `#2624`: the big arrows stand disabled in the first and last group,
    // where their press would ask for nothing (same painted position).
    const steer = effectivePlaying()!;
    const steerStarts = sectionStartsOf(steer);
    const steerGroup = readGroupIndex(steerStarts, steer.segment!);
    deps.el("read-section-prev").disabled = steerGroup <= 0;
    deps.el("read-section-next").disabled = steerGroup < 0 || steerGroup >= steerStarts.length - 1;
    if (wasHidden) placeReadSteer();
  }

  /**
   * `#442 read-strip-order`. ON A DESK THE STRIP CAN BE MOVED, by the grip at its left: the owner
   * asked to drag "that little floating controller" off whatever it covers. Kept as an offset from
   * where it docks (on the chips row), held inside the window, and remembered on this device. The
   * stylesheet draws the grip, and applies the offset, only in the desk's regime; a phone keeps the
   * strip docked under the thumb. Whether the grip is drawn is the one question asked here, so the
   * layout stays the stylesheet's to decide (`#55 voice-desktop-app`).
   */
  /** @type {{ x: number, y: number } | null} */
  let readSteerOffset: Point | null = null;
  function initializeReadSteerOffset() { readSteerOffset = storedReadSteerOffset(); }
  /** @type {{ x: number, y: number, from: { x: number, y: number } } | null} */
  let readSteerDrag: (Point & { from: Point }) | null = null;

  function storedReadSteerOffset() {
    // A browser refusing storage, or a damaged record, reads as docked (`DEVICE_SETTINGS.readSteerOffset.refused`).
    return deps.deviceSettings().get(DEVICE_SETTINGS.readSteerOffset);
  }

  function rememberReadSteerOffset() {
    try {
      deps.deviceSettings().keep(DEVICE_SETTINGS.readSteerOffset, readSteerOffset);
    } catch (_error) {
      // The strip still stays where it was put on this page when storage is unavailable.
    }
  }

  /** The strip can be moved where the stylesheet draws its grip: shown, on a desk. */
  function readSteerMovable() {
    const grip = deps.el("read-steer-grip");
    return !deps.el("read-steer").hidden && typeof grip.getClientRects === "function" && grip.getClientRects().length > 0;
  }

  /**
   * Apply the reader's offset, held so the whole strip stays inside the window, and return what was
   * applied. The docked place is measured, not assumed: the box as drawn less the offset in force.
   */
  function placeReadSteer() {
    const strip = deps.el("read-steer");
    if (readSteerOffset === null || !readSteerMovable()) {
      strip.style.removeProperty("--read-steer-dx");
      strip.style.removeProperty("--read-steer-dy");
      strip.removeAttribute("data-moved");
      return { x: 0, y: 0 };
    }
    const box = strip.getBoundingClientRect();
    const left = box.left - (parseFloat(strip.style.getPropertyValue("--read-steer-dx")) || 0);
    const top = box.top - (parseFloat(strip.style.getPropertyValue("--read-steer-dy")) || 0);
    const root = document.documentElement;
    const hold = (value: number, low: number, high: number) => Math.round(Math.min(Math.max(value, low), Math.max(low, high)));
    const x = hold(readSteerOffset.x, -left, root.clientWidth - box.width - left);
    const y = hold(readSteerOffset.y, -top, root.clientHeight - box.height - top);
    // The held place is the place from here: a drag or a grip key after a layout growth starts from
    // where the strip stands, not from an offset the window no longer allows (`#451`). Storage still
    // changes only where a move ends (`moveReadSteer`), as for a window resize.
    readSteerOffset = { x, y };
    strip.style.setProperty("--read-steer-dx", `${x}px`);
    strip.style.setProperty("--read-steer-dy", `${y}px`);
    strip.setAttribute("data-moved", "true");
    return { x, y };
  }

  /** Move the strip to an offset from its docked place (`null`: dock it) and remember it. */
  function moveReadSteer(offset: Point | null) {
    // A strip gone (the read ended under the drag) or not movable here keeps the place remembered.
    if (!readSteerMovable()) return;
    readSteerOffset = offset;
    if (offset !== null) readSteerOffset = placeReadSteer();
    else placeReadSteer();
    rememberReadSteerOffset();
  }

  /**
   * `#2266`: ON A DESK THE STRIP'S WIDTH IS THE READER'S, by the handle at
   * its right edge: applied as `--read-steer-width` (the stylesheet gives
   * the strip that width only in the desk regime; a phone's docked strip
   * is full width whatever was stored), clamped, remembered on this
   * device. The strip is centred, so its right edge tracks the pointer
   * at twice the drag distance.
   */
  let readSteerWidth: number | null = null;
  let readSteerResizeDrag: { x: number; from: number } | null = null;

  function storedReadSteerWidth(): number {
    return deps.deviceSettings().get(DEVICE_SETTINGS.readSteerWidth);
  }

  function applyReadSteerWidth(px: number): number {
    const width = clampReadSteerWidth(px);
    readSteerWidth = width;
    deps.el("read-steer").style.setProperty("--read-steer-width", `${width}px`);
    // A wider or narrower strip is held inside the window afresh.
    placeReadSteer();
    return width;
  }

  function initializeReadSteerWidth() {
    applyReadSteerWidth(storedReadSteerWidth());
  }

  function rememberReadSteerWidth() {
    if (readSteerWidth === null) return;
    try {
      deps.deviceSettings().keep(DEVICE_SETTINGS.readSteerWidth, readSteerWidth);
    } catch (_error) {
      // The width still stands on this page when storage is unavailable.
    }
  }

  /** The width can be dragged where the stylesheet draws its handle: shown, on a desk. */
  function readSteerResizable(): boolean {
    const handle = deps.el("read-steer-resize");
    return !deps.el("read-steer").hidden
      && typeof handle.getClientRects === "function" && handle.getClientRects().length > 0;
  }

  function setReadSteerWidth(px: number | null) {
    if (!readSteerResizable()) return;
    applyReadSteerWidth(px === null ? DEFAULT_READ_STEER_WIDTH_PX : px);
    rememberReadSteerWidth();
  }

  function onReadResizeDown(event: PointerEvent) {
    if (!event || (event.button !== undefined && event.button !== 0) || !readSteerResizable()) return;
    const strip = deps.el("read-steer");
    const from = typeof strip.getBoundingClientRect === "function"
      ? strip.getBoundingClientRect().width
      : (readSteerWidth ?? DEFAULT_READ_STEER_WIDTH_PX);
    readSteerResizeDrag = { x: event.clientX, from };
    const handle = deps.el("read-steer-resize");
    if (event.pointerId !== undefined && handle.setPointerCapture) handle.setPointerCapture(event.pointerId);
    if (event.preventDefault) event.preventDefault();
  }

  function onReadResizeMove(event: PointerEvent) {
    if (!readSteerResizeDrag || !event) return;
    if (event.buttons === 0) {
      onReadResizeUp();
      return;
    }
    applyReadSteerWidth(readSteerResizeDrag.from + 2 * (event.clientX - readSteerResizeDrag.x));
  }

  function onReadResizeUp() {
    if (!readSteerResizeDrag) return;
    readSteerResizeDrag = null;
    if (!readSteerResizable()) {
      applyReadSteerWidth(storedReadSteerWidth());
      return;
    }
    rememberReadSteerWidth();
  }

  // The handle is a control a keyboard can use too: Left/Right narrow and
  // widen (Shift by more), Home restores the usual width.
  function onReadResizeKey(event: KeyboardEvent) {
    if (!event || event.ctrlKey || event.altKey || event.metaKey || !readSteerResizable()) return;
    const step = event.shiftKey ? 64 : 16;
    const at = readSteerWidth ?? DEFAULT_READ_STEER_WIDTH_PX;
    const moves: Record<string, () => number | null> = {
      ArrowLeft: () => at - step,
      ArrowRight: () => at + step,
      Home: () => null,
    };
    const next = moves[event.key]!;
    if (!next) return;
    if (event.preventDefault) event.preventDefault();
    setReadSteerWidth(next());
  }

  function onReadGripDown(event: PointerEvent) {
    if (!event || (event.button !== undefined && event.button !== 0) || !readSteerMovable()) return;
    readSteerDrag = { x: event.clientX, y: event.clientY, from: readSteerOffset || { x: 0, y: 0 } };
    const grip = deps.el("read-steer-grip");
    if (event.pointerId !== undefined && grip.setPointerCapture) grip.setPointerCapture(event.pointerId);
    if (event.preventDefault) event.preventDefault(); // no text selection while it is dragged
  }

  function onReadGripMove(event: PointerEvent) {
    if (!readSteerDrag || !event) return;
    // A release this grip never heard of (outside the window, say) ends the drag here instead.
    if (event.buttons === 0) {
      onReadGripUp();
      return;
    }
    readSteerOffset = {
      x: readSteerDrag.from.x + event.clientX - readSteerDrag.x,
      y: readSteerDrag.from.y + event.clientY - readSteerDrag.y,
    };
    placeReadSteer();
  }

  function onReadGripUp() {
    if (!readSteerDrag) return;
    readSteerDrag = null;
    if (!readSteerMovable()) {
      readSteerOffset = storedReadSteerOffset();
      return;
    }
    // Stored where the drag ended, as the reading-width grip stores its width: once, not per frame.
    moveReadSteer(readSteerOffset);
  }

  // The grip is a control a keyboard can use too: the arrows move it, Shift by more, Home docks it.
  function onReadGripKey(event: KeyboardEvent) {
    // Ctrl, Alt and Meta chords are the page's and the browser's (Ctrl+Home, Alt+Left), not the grip's.
    if (!event || event.ctrlKey || event.altKey || event.metaKey || !readSteerMovable()) return;
    const step = event.shiftKey ? 48 : 12;
    const at = readSteerOffset || { x: 0, y: 0 };
    const moves: Record<string, () => Point | null> = {
      ArrowLeft: () => ({ x: at.x - step, y: at.y }),
      ArrowRight: () => ({ x: at.x + step, y: at.y }),
      ArrowUp: () => ({ x: at.x, y: at.y - step }),
      ArrowDown: () => ({ x: at.x, y: at.y + step }),
      Home: () => null,
    };
    const next = moves[event.key]!;
    if (!next) return;
    if (event.preventDefault) event.preventDefault(); // the arrows would otherwise scroll the list
    moveReadSteer(next());
  }

  /**
   * `#380 read-aloud-timeline`. The read as a line of its blocks: one button a block, as wide as what
   * it says (`chars`, else all alike), the ones heard tinted, the one being read filled. A tap on one
   * reads from there, as a tap on the block itself does. Built once a read, then only marked.
   */
  let readTimelineOf: SpeechSegment[] | null = null;
  /** `#2624`: the timeline's chunk buttons in segment order, inside their group wraps. */
  let readTimelineButtons: HTMLElement[] = [];

  function renderReadTimeline() {
    const line = deps.el("read-timeline");
    if (!line) return;
    // `#2058`: the timeline marks the painted position while a jump's voice is in flight.
    const playing = effectivePlaying();
    if (playing === null || !playing.segments || playing.segments!.length < 2) {
      if (readTimelineOf !== null) line.replaceChildren();
      readTimelineOf = null;
      readTimelineButtons = [];
      return;
    }
    if (readTimelineOf !== playing.segments!) {
      readTimelineOf = playing.segments!;
      const listedOf = (segment: SpeechSegment) => (segment.block === null ? null
        : playing.blocks && playing.blocks![segment.part]! && playing.blocks![segment.part]![segment.block!]!);
      const weights = readTimelineWeights(playing.segments!.map((segment) => {
        const listed = listedOf(segment);
        return Number(listed && listed.chars) || 1;
      }));
      // `#2624 vibe-talk-nested-chunk-navigator`: small chunks nested in
      // their big groups — every chunk boxed as before, one thin outline
      // (`.read-timeline-group` in the stylesheet) wrapped around each
      // group the big arrows jump between (`sectionStartsOf`).
      const starts = sectionStartsOf(playing);
      readTimelineButtons = [];
      const groups: HTMLElement[] = [];
      playing.segments!.forEach((segment, index) => {
        if (index === 0 || starts.includes(index)) {
          const wrap = document.createElement("span");
          wrap.className = "read-timeline-group";
          wrap.setAttribute("role", "group");
          wrap.setAttribute("aria-label", `Group ${groups.length + 1} of ${starts.length}`);
          groups.push(wrap as unknown as HTMLElement);
        }
        const button = document.createElement("button");
        button.type = "button";
        button.className = "read-timeline-block";
        const listed = listedOf(segment);
        button.setAttribute("style", `--block-weight: ${weights[index]!}`);
        // `read-chunk-balance`. A piece after the first of its drawn block stands closer to the one before:
        // the line reads as the message's blocks, each of its pieces — a first step to the
        // documents-view navigator's levels.
        if (listed && Number.isInteger(listed.piece) && (listed.piece as number) > 0) button.setAttribute("data-continues", "");
        button.setAttribute("aria-label", `Read from block ${index + 1} of ${playing.segments!.length}`);
        button.addEventListener("click", () => { jumpReading(index); });
        readTimelineButtons.push(button as unknown as HTMLElement);
        (groups[groups.length - 1] as unknown as HTMLElement).appendChild(button);
      });
      line.replaceChildren(...groups);
    }
    readTimelineButtons.forEach((button, index) => {
      button.setAttribute("aria-current", index === playing.segment! ? "true" : "false");
      button.toggleAttribute("data-heard", index < playing.segment!);
    });
  }

  /**
   * Move the read in progress to part `index` of it. The same row, read again from there under a new
   * selection, so the server cuts off what it was saying and begins the block asked for.
   */
  /** `#2058`: the read as the arrows see it — the painted jump target while its voice is in flight. */
  function effectivePlaying(): Playing | null {
    if (nowPlaying !== null) return nowPlaying;
    if (jumpPaint === null) return null;
    return {
      id: jumpPaint.id, kind: jumpPaint.document ? "document" as const : "message" as const,
      document: jumpPaint.document, segments: jumpPaint.segments, segment: jumpPaint.segment,
      blocks: jumpPaint.blocks, parts: jumpPaint.parts, paused: false, digest: jumpPaint.digest,
    } as Playing;
  }

  function jumpReading(index: number, reason: ReadReason = "jump", heardMs = 0) {
    const playing = effectivePlaying();
    if (playing === null || !playing.segments) return false;
    const at = Math.max(0, Math.min(playing.segments!.length - 1, index));
    const segment = playing.segments![at]!;
    // The read goes on, only from elsewhere: its stop keeps the media keys and the audio output,
    // which a jump from a media key could not take back without a gesture.
    // `#434 read-aloud-pause`: a jump made while held cues the block up HELD — Next on a steering
    // wheel is not a Play the reader never pressed.
    const hold = readingPaused();
    // `#2058`: paint the target NOW, synchronously, before any speech work: the
    // position, block light and scroll move in this frame, paused or playing, and
    // the restart below only makes the voice follow. A later press overwrites this
    // paint and bumps the ticket, so audio in flight for the old position is dropped.
    jumpPaint = { id: playing.id, segment: at, segments: playing.segments!, blocks: playing.blocks, parts: playing.parts, document: playing.document, digest: playing.digest };
    playing.segment = at;
    showReadingPosition();
    noteReadStop("jump");
    readJumping = true;
    readJumpPending = true;
    // `#2266`: a document jump re-enters `readDocument` in its model space:
    // the segment's prepared piece becomes the model block and piece it is of.
    const documentFrom = (): ReadFrom => {
      if (segment.block === null) return { part: segment.part, block: null, hold, reason, heardMs };
      const listed = playing.blocks && playing.blocks[segment.part] ? playing.blocks[segment.part]! : null;
      if (!listed) return { part: segment.part, block: segment.block, hold, reason, heardMs };
      const { block, piece } = documentModelPieceForListed(listed, playing.document!.kinds, segment.block);
      return { part: segment.part, block, piece, hold, reason, heardMs };
    };
    try {
      // `#1039 documents-read-parity`: a document read is rebuilt from its retained payload.
      deps.guardQuietly(() => playing.kind === "document" && playing.document
        ? readDocument(playing.document, documentFrom())
        // `#3505`: a jump is the same read, so it carries the words that read started with.
        : readAloud(playing.parts, { part: segment.part, block: segment.block, hold, reason, heardMs, digest: playing.digest }))();
    } finally {
      readJumping = false;
    }
    return true;
  }

  /** True while `jumpReading` stops the read it is about to start again elsewhere. */
  let readJumping = false;

  /**
   * `#1872 vibe-talk-read-no-audio-retry`. Segments of the read in progress already given
   * their one retry, by segment index. Held in this scope, not a read's, because the retry
   * itself restarts the read (`jumpReading`): a per-read set would be born empty at the
   * very failure it exists to bound. Cleared when a read stops for any other reason, so a
   * read the reader starts themselves always has its retry.
   */
  const segmentRetries = new Set<number>();

  /**
   * `#2625 vibe-talk-read-aloud-block0-asked-twice`. Per ticket-and-block, how often the
   * page's own machinery has asked without a fresh gesture (`createBlockAskLedger` in
   * web/src/core/speech): the cap a resume, a view-switch carry or a retry cannot pass.
   */
  const blockAskLedger = createBlockAskLedger(READ_REASK_LIMIT);

  /**
   * `#1872`. Try segment `at` once more, on fresh tickets, by the jump path: a part that
   * arrived with no speech in time (`no_audio`), or truncated or undecodable
   * (`malformed`), may be a slow vendor or an aborted prefetch rather than a dead one.
   * False where that segment already had its retry, so the caller gives up as before.
   */
  function retrySegmentOnce(at: number): boolean {
    if (segmentRetries.has(at)) return false;
    segmentRetries.add(at);
    forgetPreparedSpeech();
    return jumpReading(at, "retry");
  }

  /**
   * `#2623 vibe-talk-autoplay-back-to-previous-message`. Keep a message read heard to its end on the
   * trail Back walks, at the place it ended: a cloud read's final segment, a device read's final
   * chunk. Only the three heard-to-its-end paths call this; a document never reaches one.
   */
  function rememberFinished(parts: string[], segments: readonly SpeechSegment[] | undefined, chunk: number | undefined, whereItStood = false) {
    if (!deps.rememberFinishedRead) return;
    // `#3239`: a read left part-way returns where it stood, not to its end.
    // `#3505`: the clock names where it stood, as a capture's does.
    if (whereItStood && nowPlaying !== null) syncDueSegment(nowPlaying);
    const standing = whereItStood && nowPlaying !== null && segments
      ? segments[nowPlaying.segment || 0] : null;
    const last = standing ?? (segments && segments.length > 0 ? segments[segments.length - 1]! : null);
    // `#3239`: its last sentence, from the lit rows where they stand.
    let heardMs = 0;
    const playing = nowPlaying;
    if (!whereItStood && playing !== null && last && last.block !== null && playing.blocks) {
      const listed = playing.blocks[last.part]?.[last.block];
      const chars = Number(listed && listed.chars) || 0;
      const lit = litRowsFor(playing.parts, last);
      const sentences = lit.length > 0 ? lit[0]!.sentences : [];
      const total = sentences.reduce((sum, one) => sum + one.length, 0);
      if (chars > 0 && total > 0 && sentences.length > 1) {
        const before = sentences.slice(0, -1).reduce((sum, one) => sum + one.length, 0);
        heardMs = Math.round((before / total) * chars * speakingPerChar() * 1000);
      }
    }
    deps.rememberFinishedRead(parts, {
      part: last ? last.part : 0,
      block: last ? last.block : null,
      chunk: typeof chunk === "number" ? chunk : null, heardMs,
    });
  }

  /**
   * `#886 voice-page-autoplay`. A read heard to its end, stopped: where autoplay may go on (`goingOn`), as a jump
   * does, keeping the media keys and the audio output, which the next read, started from no gesture (a locked
   * phone, a steering wheel), could not take back.
   */
  function endReadGoingOn(goingOn: boolean) {
    // `#2864 vibe-talk-react-keeps-reading`: a message's last words, taken before the stop puts the light out,
    // and React's moment after it begun before the stop runs, so the strip never goes from under the thumb.
    const finished = nowPlaying !== null && nowPlaying.kind !== "document" ? nowPlaying : null;
    const heard = finished === null ? null : sentenceHeardNow(finished) ?? heardFromCopy(finished);
    if (heard !== null) armReadEndReact(heard);
    // `#3505`: a read heard to its end isn't a place to reopen at. Autoplay's next read,
    // where one starts, writes its own.
    if (finished !== null) { clearReaderPlace(); pendingPlace = null; }
    readJumping = goingOn;
    readEnding = true;
    try {
      stopReading();
    } finally {
      readJumping = false;
      readEnding = false;
    }
  }

  /** `#2864`. React's moment after a message read heard to its end: `heard` its last words, for `READ_END_REACT_MS`. */
  function armReadEndReact(heard: { held: HeldSentence; anchor: { getBoundingClientRect(): DOMRect } | null }) {
    if (readEndReact !== null) clearTimeout(readEndReact.timer);
    readEndReact = { held: heard.held, anchor: heard.anchor, timer: setTimeout(() => endReadEndReact(true), READ_END_REACT_MS) };
  }

  /** `#2864`. React's moment after a read is over; `render` draws the strip again (it goes where nothing plays). */
  function endReadEndReact(render: boolean) {
    if (readEndReact === null) return;
    clearTimeout(readEndReact.timer);
    readEndReact = null;
    if (render) renderReadSteer();
  }

  /**
   * `#2864`. The words of the message `playing` reads where no row draws them to light or hold: what the device
   * voice is saying, else the start of the message as the page holds it. Null where the page holds none of it.
   */
  function heardFromCopy(playing: Playing): { held: HeldSentence; anchor: null } | null {
    const segment = playing.segments ? playing.segments[playing.segment || 0] : null;
    const id = segment && Array.isArray(playing.parts) && playing.parts[segment.part] ? String(playing.parts[segment.part]) : playing.id;
    const spoken = playing.utterance && typeof playing.utterance.text === "string" ? wordsOf(playing.utterance.text) : "";
    const message = spoken === "" ? readableMessage(id) : null;
    const text = spoken !== "" ? spoken : message ? wordsOf(String(message.content || "")) : "";
    if (text === "") return null;
    // A quote is a few words to answer, not the whole message again.
    const cut = text.length <= REACT_QUOTE_MAX_CHARS ? text
      : `${text.slice(0, text.lastIndexOf(" ", REACT_QUOTE_MAX_CHARS) > 0 ? text.lastIndexOf(" ", REACT_QUOTE_MAX_CHARS) : REACT_QUOTE_MAX_CHARS)}…`;
    return { held: { id, text: cut, box: null }, anchor: null };
  }

  /**
   * `#886 voice-page-autoplay`. After a read heard to its end and its archive (`archived`): autoplay's next read,
   * or, where none started, the media keys and the audio output given back as an ordinary stop gives them.
   *
   * `#3469`: reading infrastructure by hand works exactly as it always has — a tap, a
   * card press and the read key hand ids straight to `readAloud`, and both server
   * routes are explicit by-id lookups — and only the ending differs. Every ending
   * (the cloud finish, the device finish, Next on the last part either way) archives
   * through `dismissMessages`, whose central filter leaves system ids out, so a
   * weekly envelope heard whole isn't greyed, folded or offered an Undo. What reads
   * next is found before that archive either way, so the sweep still advances.
   *
   * The archive is evaluated as this call's argument, and its own capture can notice a swap and
   * run the forget (`#3469`). `stands`, the ending's capture, is therefore asked here before the
   * advance runs: autoplay's `markOwn` calls `dismissMessages` again with the old own-message
   * ids, and that second call would capture fresh, find the screen already claimed for the
   * replacement, and write a Done under it. The mark and the advance were the exposure, and both
   * sit behind this ask; the finished read's hold in the settle takes the same one, for an
   * advance that opened a thread while the credential went.
   */
  function goOnAfterRead(next: ((archived: Promise<unknown>) => boolean | Promise<boolean>) | null, archived: Promise<unknown>, finishedParts: readonly string[] | undefined, stands: () => boolean) {
    if (!stands() || next === null) return;
    readJumping = true;
    let outcome: boolean | Promise<boolean> = false;
    try {
      outcome = next(archived);
    } finally {
      readJumping = false;
    }
    const settle = (started: boolean): void => {
      // `#2623` (liaison 1497): the message just finished stays in place and visible under the
      // shared hold until the reader moves on; only an advance that started earns it.
      if (started && stands() && finishedParts && deps.holdFinishedRead) deps.holdFinishedRead(finishedParts);
      // Nothing started (none left below, or the row gone): a read starts by marking itself pending, at once.
      if (nowPlaying === null && pendingRead === null) {
        releaseMediaSession();
        quietReadAloudContext();
      }
    };
    // `#3416`: a thread opening first keeps the media keys and the audio output through
    // the opening, and settles by whether a read started in it.
    if (outcome instanceof Promise) void outcome.then(settle, () => settle(false));
    else settle(outcome);
  }
  /**
   * `#442 read-strip-order`. True from a jump until the block jumped to plays or fails: the bar keeps
   * Pause and Stop where they were through the wait, rather than giving the thumb's place to a Stop
   * that leaves reading mode for the moment the next block is still being fetched.
   */
  let readJumpPending = false;
  /**
   * `#2058 vibe-talk-reader-arrows-instant`. The position an arrow press has already
   * painted while its speech restart is still in flight: the UI state is authoritative
   * and the audio follows it, so the block light, the strip count and the follow scroll
   * read this while `nowPlaying` is torn down, and the rebuilt read takes over from it.
   */
  let jumpPaint: { id: string; segment: number; segments: SpeechSegment[]; blocks: Playing["blocks"]; parts: string[]; document: DocumentPayload | undefined; digest?: string | null } | null = null;
  /**
   * `scrubber-full-width`. True from `recoverRead` stopping a read cut off until its retry is under way
   * (then `readJumpPending`) or abandoned: the strip stays up through the wait, as through a jump's.
   */
  let readRecovering = false;

  /** Previous (-1) or Next (+1). Previous on the first block starts it again. */
  function stepReading(delta: number) {
    const playing = effectivePlaying();
    // `#3505`: a press steps from the paragraph being heard, as a capture names it.
    if (playing !== null && nowPlaying === playing) syncDueSegment(playing);
    // `#2623`: a device read has no segments to step, but its first chunk still goes back.
    if (playing !== null && !playing.segments) {
      if (delta < 0 && playing.chunk === 0) return goBackToPrevious();
      if (delta <= 0 || playing.kind === "document") return false;
      if (goForwardOnTrail()) return true;
      // As at the device finish: the ending captures before it
      // remembers, measures or archives, and a press whose credential
      // went answers true, because the press was consumed and falling
      // through would start something else.
      const stands = capture();
      if (!stands()) return true;
      rememberFinished(playing.parts, undefined, playing.chunk);
      const next = deps.nextAfterRead ? deps.nextAfterRead(playing.parts) : null;
      endReadGoingOn(next !== null);
      setReadState("ready");
      if (!stands()) return true;
      goOnAfterRead(next, deps.guardQuietly(() => deps.dismissMessages({ messages: playing.parts }))(), playing.parts, stands);
      return true;
    }
    if (playing === null || !playing.segments) return false;
    // `#2266`: on a document the thin arrows step visible chunks — one
    // model block a press, so every step changes the lit chunk (a
    // table's remaining rows are one chunk, stepped over whole).
    if (playing.kind === "document" && playing.document?.kinds?.length) {
      const current = modelBlockOfPlaying(playing);
      if (current !== null) {
        const last = playing.document.kinds.length - 1;
        if (delta > 0 && current >= last) {
          endReadGoingOn(false);
          setReadState("ready");
          return true;
        }
        const target = segmentOfModelBlock(playing, Math.max(0, Math.min(last, current + delta)));
        if (target !== -1) return jumpReading(target);
      }
    }
    if (delta > 0 && playing.segment! + 1 >= playing.segments!.length) {
      // `#1039 documents-read-parity`: finishing a document archives nothing and goes nowhere.
      if (playing.kind === "document") {
        endReadGoingOn(false);
        setReadState("ready");
        return true;
      }
      // `#3239`: Forward first returns where Back left, before finishing.
      if (goForwardOnTrail()) return true;
      // Next on the last block finishes the message, exactly as hearing it out
      // does (owner reply 205): stop, and archive it as read. Autoplay's next
      // read is consulted the same way, so with Autoplay on the read goes on.
      // The ending's capture comes first, as above, and a consumed
      // press still answers true where it doesn't stand.
      const stands = capture();
      if (!stands()) return true;
      rememberFinished(playing.parts, playing.segments, playing.chunk);
      const next = deps.nextAfterRead ? deps.nextAfterRead(playing.parts) : null;
      endReadGoingOn(next !== null);
      if (!stands()) return true;
      goOnAfterRead(next, deps.guardQuietly(() => deps.dismissMessages({ messages: playing.parts }))(), playing.parts, stands);
      return true;
    }
    // `#2623 vibe-talk-autoplay-back-to-previous-message`. Previous on the first chunk goes back to
    // the last chunk of the message read before this one, where the trail has one, as though the two
    // were one connected stream: the page opens and lands its row (through the one target landing),
    // and this owner reads it where it ended, held where this read is held. Back archives nothing,
    // marks nothing read and starts nothing by itself afterwards; with an empty trail, or no row to
    // land on, Previous keeps its old meaning and the chunk starts again.
    if (delta < 0 && (playing.segment === undefined || playing.segment === 0) &&
        (typeof playing.chunk !== "number" || playing.chunk === 0) && goBackToPrevious()) {
      return true;
    }
    return jumpReading(playing.segment! + delta);
  }

  /**
   * `#2623`. The reader's Back to the message read before this one: take it off the trail, have the
   * page land its row, and read it where it ended. False where the trail is empty or no row stands
   * for it, and the caller keeps Previous's old meaning. A device read has no segments to step, so
   * its caller reaches here on its chunk alone.
   */
  function goForwardOnTrail(): boolean {
    const redo = deps.takeForwardRead ? deps.takeForwardRead() : null;
    if (redo === null || redo.parts.length === 0) return false;
    leavingForTrail = true;
    if (deps.landOnPreviousRead) deps.landOnPreviousRead(redo.parts);
    const hold = readingPaused();
    deps.guardQuietly(() => readAloud([...redo.parts], {
      part: redo.at.part, block: redo.at.block,
      ...(redo.at.chunk !== null ? { chunk: redo.at.chunk } : {}), hold,
      heardMs: redo.at.heardMs || 0,
    }))();
    leavingForTrail = false;
    return true;
  }

  function goBackToPrevious(): boolean {
    // #3416 reverse-autoplay-unread: reverse Back exits the top to the previous unread, never the archived trail.
    // It marks nothing the reader heard read, because only the first paragraph was heard; K
    // presses land K unread messages back, each at its top, however the read was started.
    // A pause travels with it (`#434`): the arrow isn't a Play nobody pressed, on either voice.
    // With autoplay off or forward, `#2623` below stands exactly.
    const here = effectivePlaying();
    if (here !== null && here.kind !== "document" && deps.previousUnreadRead?.(here.parts, readingPaused())) return true;
    if (!deps.takePreviousRead || !deps.landOnPreviousRead) return false;
    const entry = deps.takePreviousRead();
    if (entry === null || entry.parts.length === 0) return false;
    // `#3239`: where Back leaves is where Forward returns, and a row the
    // page no longer draws still reads - landing is best effort.
    const leaving = effectivePlaying();
    if (leaving !== null && nowPlaying === leaving) syncDueSegment(leaving);
    if (leaving !== null && deps.rememberForwardRead) {
      const segment = leaving.segments ? leaving.segments[leaving.segment || 0] : null;
      deps.rememberForwardRead(leaving.parts, {
        part: segment ? segment.part : 0, block: segment ? segment.block : null,
        chunk: typeof leaving.chunk === "number" ? leaving.chunk : null, heardMs: heardInSegment(leaving).heardMs,
      });
    }
    leavingForTrail = true;
    deps.landOnPreviousRead(entry.parts);
    const hold = readingPaused();
    deps.guardQuietly(() => readAloud([...entry.parts], {
      part: entry.at.part, block: entry.at.block,
      ...(entry.at.chunk !== null ? { chunk: entry.at.chunk } : {}), hold, heardMs: entry.at.heardMs || 0,
    }))();
    leavingForTrail = false;
    return true;
  }

  /**
   * `#2624 vibe-talk-nested-chunk-navigator`, replacing the `#627
   * scrubber-thumb-arrows` rule as revised by `#2266` (big Previous went
   * to the current group's start first, then the previous group's; big
   * Next to the next start). The big arrows now always change group:
   * Next lands on the first small chunk of the next group, Previous on
   * the first small chunk of the previous group, from anywhere in the
   * group; at the last or first group the press asks for nothing and
   * its arrow stands disabled (`renderReadSteer`). The small arrows
   * (`stepReading`) keep stepping one inner chunk across group borders,
   * and the count keeps naming small chunks ("k of K").
   */
  function stepSection(delta: number) {
    const playing = effectivePlaying();
    if (playing !== null && nowPlaying === playing) syncDueSegment(playing);
    if (playing === null || !playing.segments) return false;
    const target = readGroupTarget(sectionStartsOf(playing), playing.segment!, delta);
    return target === -1 ? false : jumpReading(target);
  }

  /**
   * `#434 read-aloud-pause`. ONE STATE PATH for pausing a read. The Read button (Pause while a read
   * plays, Resume while it is held), the media session's play/pause and the keys all come here and
   * nowhere else, so they can never disagree about whether the voice is held (`#537
   * scrub-bar-no-play-pause` took the strip's own Pause/Play away: the bar has it).
   * `renderReadTransport` is its one rendering: every control that says the act reads it.
   */
  function readingPaused() {
    return readerIntent.held() || (nowPlaying !== null && nowPlaying!.paused === true);
  }

  /** What every transport control says now, from the one state: strip, Read button, data hooks. */
  function renderReadTransport() {
    const paused = readingPaused();
    const strip = deps.el("read-steer");
    if (strip) strip.setAttribute("data-paused", paused ? "true" : "false");
    renderStripSlot();
    // `#821 voice-page-read-aloud-react`. React, while a pause holds words to reply to; `#828
    // voice-page-read-nav-center`, and while the read plays, when pressing it pauses on what is being heard.
    // `#2864`: a pause that held no words still has the message's own to reply to.
    // Through a jump's or a recovery's wait it keeps its place in the row, which stays centred, and waits too.
    const react = deps.el("read-react");
    if (react) {
      const waiting = nowPlaying === null && (readJumpPending || readRecovering) && readEndReact === null;
      // `#2864 vibe-talk-react-keeps-reading`: React stays, pressable, through its moment after a read heard to
      // its end, and a pause that held nothing still has the message's words to reply to (`reactToHeldSentence`).
      const hidden = nowPlaying === null && !waiting && readEndReact === null;
      if (react.hidden !== hidden) react.hidden = hidden;
      // `#2006`: a document read Reacts on its lit block, so it waits only
      // where its surface offered no React (no `onReact` on the read).
      const idle = waiting ||
        (nowPlaying !== null && nowPlaying!.kind === "document" && !nowPlaying!.document?.onReact);
      if (react.disabled !== idle) react.disabled = idle;
    }
    const button = deps.el("read-aloud");
    if (button) {
      button.setAttribute("data-paused", paused ? "true" : "false");
      // As `renderControls` states it, kept here for the starts, holds and stops between its draws
      // (`#451 read-strip-followups`).
      button.setAttribute("data-active", readingMode || readInProgress() || pendingRead !== null ? "true" : "false");
      // `#2283`: the same fact on the root, kept here as `data-active` is (`#451` above).
      document.documentElement.toggleAttribute("data-read-active", readingMode || readInProgress() || pendingRead !== null);
    }
    if (nowPlaying !== null || (pendingRead === null && !readJumping)) {
      readJumpPending = false;
      readRecovering = false;
    }
    const label = deps.el("read-aloud-label");
    if (label) {
      // `#451 read-strip-followups`. A read in progress is what makes Read its Pause, in the mode or
      // out of it: s reads one message without entering the mode (`readFromKeyboard`), and that read
      // is paused, resumed and stopped from the bar like any other. A read still being fetched
      // (`pendingRead`) cannot be paused — there is no clock to hold — so there Read is the Stop that
      // cancels it, as it already was in the mode with nothing playing; out of the mode it used to
      // say Read and enter the mode over the fetch.
      label.textContent = readInProgress() || (pendingRead !== null && paused) ? (paused ? "Resume" : "Pause")
        : readingMode || pendingRead !== null ? "Stop"
        : "Read";
    }
    // `#442 read-strip-order`. While Read is the read's Pause or Resume, the way out stands beside
    // it; with nothing playing, Read is that way out itself and the second button would repeat it.
    // `#451 read-strip-followups`: beside it for a read started with s too, whose one block draws no
    // strip to stop it from.
    const stop = deps.el("read-aloud-stop");
    if (stop && button) stop.hidden = button.hidden || !readInProgress();
    // `#2283`: Stop standing, on the root beside its own `hidden`, for the dock gates.
    if (stop) document.documentElement.toggleAttribute("data-read-stop", !stop.hidden);
    renderReadLayout();
  }

  /**
   * `scrubber-full-width`. The owner, 2026-10-27, of a phone: "I would like the scrubber bar to the
   * full width and the flush with the top of the bottom row of the controls. Those other controls
   * you don't need to access while we are in active playback mode." So while the strip is up the
   * root says whether its read is `playing` or `paused` (`data-read-strip`; absent with no strip),
   * and the stylesheet lays a phone out for it: the strip a full-width row on the dock, and the
   * bar's second row and the chips gone while it plays.
   *
   * PAUSED IS NOT STOPPED. A pause brings the chips back, which float and move nothing, and keeps
   * the rest: the second row coming back would resize the list and lift the strip on every pause and
   * resume, and a pause is the moment the reader reaches for the strip or the row's Reply (the car
   * view's "pause, dictate, reply, resume"). Stop, or the read's end, takes the strip away and puts
   * everything back. A desk keeps its layout: nothing there reads this.
   */
  /** `#2347`: whether the strip stood when the read's layout last ran (`renderReadLayout`). */
  let layoutStripShown = false;
  function renderReadLayout() {
    const strip = deps.el("read-steer");
    if (!strip) return;
    // A strip held up through a jump or a recovery (`renderReadSteer`) goes when that ends with nothing playing;
    // one standing for React alone (`#821`) stays while the read plays or its pause holds words.
    // `#2864`: and one held for React's moment after a read heard to its end stays until that moment ends.
    if (!strip.hidden && readingPosition() === "" && !readJumpPending && !readRecovering && !reactAlone() && readEndReact === null) {
      strip.hidden = true;
      renderReadTimeline();
    }
    const root = document.documentElement;
    // `#2283 vibe-talk-root-has-rules`. The strip standing for React alone, named on the
    // main screen beside the strip's own state (settled above and in `renderReadSteer`,
    // which reaches here through `renderReadTransport`): the scrollers' foot room reads
    // it there instead of the frame re-searching for the strip on every toggle.
    const screen = deps.el("screen-main");
    if (screen) screen.toggleAttribute("data-react-steer", !strip.hidden && strip.hasAttribute("data-react-only"));
    const was = root.getAttribute("data-read-strip");
    // `#821`: a strip standing for React alone is no read in progress: the layout stays as it was.
    if (strip.hidden || strip.hasAttribute("data-react-only")) root.removeAttribute("data-read-strip");
    // Held through a jump, it says what it said: a held read's jump cues its block up held.
    else if (nowPlaying !== null) root.setAttribute("data-read-strip", readingPaused() ? "paused" : "playing");
    // `#2347`: the strip came up, went, or changed its state: measured now, not a frame later.
    const shown = !strip.hidden;
    if (deps.readStripChanged && (root.getAttribute("data-read-strip") !== was || shown !== layoutStripShown)) deps.readStripChanged();
    layoutStripShown = shown;
  }

  /** A read is playing or held, or moving to another of its blocks (`readJumpPending`). */
  function readInProgress() {
    return nowPlaying !== null || readJumpPending;
  }

  /**
   * `#1856 vibe-talk-read-aloud-follow-not-yanked-up`. Whether Read is actively following:
   * a message (not a document, whose surface is its own) is playing and not held, so the
   * follow is keeping its sentence on screen and the scroll holders must stand down for
   * it (`createScrollKeeping.readFollowing`, `createThreadEntry.readFollowing`).
   */
  function readFollowing() {
    // `#2527`: a follow the reader's own scroll has paused (`#1587`, or before the read began) will
    // not put them back, so the holders keep the reader's place instead of standing down for it.
    return nowPlaying !== null && nowPlaying.kind !== "document" && nowPlaying.paused !== true &&
      !followPause.isPausedFor(nowPlaying.id);
  }

  /** Hold the read (`true`) or carry on from where it was held (`false`). The one path. */
  function setReadingPaused(paused: boolean) {
    if (paused) pauseReading();
    else resumeReading();
  }

  /** The toggle every Pause/Play control is. */
  function toggleReadingPaused() {
    setReadingPaused(!readingPaused());
  }

  /**
   * Pause what is being read where it is, and carry on from there. Played through Web Audio, the
   * audio clock simply stops; played by an `<audio>` element, the element pauses; said by the
   * device voice, it stops at the sentence, which the resume says again (`pauseTransport`, its own
   * because its timers are its own; `#554 read-pause-reply-resume`). The position — the block, and
   * where in it the clock had got to, or the sentence — is kept.
   */
  /**
   * `#2625 vibe-talk-read-aloud-block0-asked-twice`. How much of the part being heard had been
   * heard, from its player's own timeline — the arithmetic the sentence light already trusts
   * (`heardPosition`), with the part's expected length from its text at the learned pace while
   * its audio is still arriving. A held or carried read resumes from here, never from the top
   * of a block already heard.
   */
  function heardInSegment(playing: Playing): { heardMs: number; done: boolean } {
    const player = playing.players && typeof playing.segment === "number" ? playing.players[playing.segment] : undefined;
    const timeline = player && typeof player.timeline === "function" ? player.timeline() : null;
    // `#3505`: a held cue whose audio hasn't arrived has no timeline yet, and it stands
    // exactly where it was cued — not at its paragraph's top.
    if (timeline === null || timeline.startsAt === null || readAloudContext === null) {
      return { heardMs: playing.heardMs ?? 0, done: playing.heardDone === true };
    }
    const segment = playing.segments ? playing.segments[playing.segment || 0] : null;
    const listed = segment && segment.block !== null && playing.blocks ? playing.blocks[segment.part]?.[segment.block] : null;
    const chars = Number(listed && listed.chars) || 0;
    return heardPosition(timeline, speakerNow(), chars * speakingPerChar() * 1000);
  }

  function pauseReading() {
    // `#3238`: intent first, synchronously, whatever phase the read is in.
    if (pendingRead !== null || readJumpPending || readRecovering) {
      if (readerIntent.state() === "idle") readerIntent.begin();
      readerIntent.pause();
      renderReadTransport();
      saveReaderPlace(true);
    }
    const playing = nowPlaying;
    if (playing === null || playing.paused) return;
    if (readerIntent.state() === "idle") readerIntent.begin();
    readerIntent.pause();
    // `#821 voice-page-read-aloud-react`. What is being heard, read before the transport holds: the device
    // voice's pause empties its engine, and with it what the sentence is timed by.
    const heard = sentenceHeardNow(playing);
    const audio = playing.audio;
    if (typeof playing.pauseTransport === "function") {
      playing.pauseTransport();
    } else if (audio && audio.hearsSpeech === true) {
      if (readAloudContext === null || typeof readAloudContext.suspend !== "function") return;
      // A pause stops the clock at once: the keep-alive is only for a read that has ENDED,
      // whose next read should not start cold (`#1800`).
      quietReadAloudContext(true);
    } else if (audio && typeof audio.pause === "function") {
      audio.pause();
    } else {
      return;
    }
    const heldAt = heardInSegment(playing);
    nowPlaying = { ...nowPlaying!, paused: true, wasHeld: true, heardMs: heldAt.heardMs, heardDone: heldAt.done };
    holdReadingSentence(heard);
    mediaSessionState("paused");
    // The strip and the transport, React with them (`renderReadSteer` draws the transport too).
    renderReadSteer();
    // `#3505`: a hold is a place, written at the instant of the hold.
    saveReaderPlace(true);
  }

  /**
   * `#1967 vibe-talk-reader-pause-on-any-composer`. THE choke point every reply-composer path goes
   * through: a reply composer taking the focus (the read controls' one `focusin` listener), or
   * dictation starting into one (the dictation's own guard), holds a playing read here, before any
   * microphone can hear it, and remembers that the composer held it. A read already held — by the
   * reader's own Pause, or by an earlier composer — is not claimed: its Send leaves it held (`#554`).
   * Whether this call held the read.
   */
  function pauseForComposer(): boolean {
    if (readingPaused()) return false;
    if (nowPlaying === null && pendingRead === null && !readJumpPending && !readRecovering) return false;
    pauseReading();
    if (!readingPaused()) return false;
    composerHeldRead = true;
    return true;
  }

  /**
   * `#1967 vibe-talk-reader-pause-on-any-composer`. A reply sent from a composer that held the read:
   * carry on from where it was held, never from its first block. A composer that held nothing (the
   * reader had paused by hand, or nothing was reading) sends and leaves the read as it was. Whether
   * this call carried the read on.
   */
  function resumeComposerHeldRead(): boolean {
    if (!composerHeldRead) return false;
    composerHeldRead = false;
    if (!readingPaused()) return false;
    resumeReading();
    return true;
  }

  /**
   * Whether the read being held can no longer be carried on as it stands: a part failed while it
   * was held, its audio context is gone, or the speech ticket its unplayed parts were asked for
   * under has ended (`#368 speech-ticket-gone`, `#290 speech-ticket-refresh`). A pause may last
   * the rest of a journey; the ticket lasts ten minutes.
   */
  function heldReadStale(playing: Playing) {
    if (playing.stale === true) return true;
    const audio = playing.audio;
    if (audio && audio.hearsSpeech === true &&
        (readAloudContext === null || readAloudContext.state === "closed")) return true;
    if (playing.kind === "document") {
      // `#1039 documents-read-parity`: a document read has the one ticket it was captured with,
      // and nothing prepared by part id to ask after.
      if (playing.streamed !== true || !Array.isArray(playing.tickets)) return false;
      const onlyTicket = playing.tickets[0];
      return onlyTicket ? ticketEnded(onlyTicket, speechDeadlineNow()) : false;
    }
    if (playing.streamed !== true || !Array.isArray(playing.parts)) return false;
    if (!Array.isArray(playing.tickets)) {
      return playing.parts.some((part) => preparedEntry(part) === null);
    }
    // The tickets AS CAPTURED for this read, for its unheard parts only: what is prepared now may
    // have been re-minted under it (a scroll prepares again), and a fresh entry there says nothing
    // about the dead URL this read would still fetch. A part already heard needs no ticket.
    const now = speechDeadlineNow();
    const ahead = new Set((Array.isArray(playing.segments!) ? playing.segments!.slice(Math.max(0, playing.segment || 0)) : [])
      .map((segment) => segment.part));
    for (const part of ahead) {
      const ticket = playing.tickets[part]!;
      if (!ticket) continue;
      if (ticketEnded(ticket, now)) return true;
      const entry = preparedEntry(playing.parts[part]!);
      if (entry === null || entry.url !== ticket.url) return true;
    }
    return false;
  }

  /**
   * Carry a held read on by reading its held block again: a fresh ticket and a fresh voice
   * session, asked for by the ordinary tap path, which prepares again whatever has ended. The
   * reader hears that one block from its start rather than a failed read.
   */
  function restartHeldBlock(playing: Playing) {
    nowPlaying = { ...playing, paused: false, stale: false };
    renderReadTransport();
    const at = playing.segment!;
    // `#2625 vibe-talk-read-aloud-block0-asked-twice`. A held read resumes from what was
    // heard: a block heard to its end is not asked for again (the read goes on to the next
    // one), and a block part-heard is asked for only because its audio is gone — and then
    // played from where it was heard to, not from its top.
    const heldAt = heardInSegment(playing);
    const done = playing.heardDone === true || heldAt.done;
    // `#3505`: the fresh ticket is at the pace standing now, which a reader who changed it
    // while held chose on purpose; what they heard at the old one is scaled into it.
    const heardMs = heardMsAtPace(Math.max(playing.heardMs ?? 0, heldAt.heardMs),
      playing.pace !== undefined ? playing.pace : null, paceToRead());
    if (Array.isArray(playing.segments!) && playing.segments![at]!) {
      if (done) {
        // Heard to its end and nothing after it: the read is over, not to be asked again.
        if (at + 1 >= playing.segments!.length) { stopReading(); return; }
        if (jumpReading(at + 1, "resume")) return;
      } else if (jumpReading(at, "resume", heardMs)) return;
    }
    if (playing.kind === "document" && playing.document) {
      const payload = playing.document;
      deps.guardQuietly(() => readDocument(payload, { part: 0, block: null, reason: "resume", heardMs }))();
    } else if (Array.isArray(playing.parts) && playing.parts.length > 0) {
      deps.guardQuietly(() => readAloud(playing.parts, { part: 0, block: null, reason: "resume", heardMs, digest: playing.digest }))();
    }
  }

  // --- a read cut off on the way: `#487 read-aloud-recovery` -----------------------------------------
  //
  // The owner, 2026-10-23: a read "just died spontaneously before finishing the message and clicking it
  // again. Got no response." The server had restarted under it (a deploy), and a restarted server has
  // forgotten every ticket it minted: the read's next request was a 404, the read ended, and every later
  // tap played another URL prepared before the restart, failing the same way. Now a streamed part that
  // fails forgets what was prepared and starts the read again from that part, after a short wait for a
  // server that is coming back, a few times before it says the message could not be played.

  // How long to wait before each try at starting a cut-off read again (`READ_RECOVERY_WAITS_MS`,
  // `recoveryWait`) is web/src/core/speech's.

  /**
   * Start read `parts` again from `from` (`{part, block, recovery}`) after `wait` ms, on fresh tickets.
   * Until then the row shows the read as asked for, and a tap on it, or on any other, is the reader's
   * own choice, which the try then leaves alone.
   *
   * @param {Array<string>} parts
   * @param {{part: number, block: number | null, recovery: number}} from
   * @param {number} wait
   */
  function recoverRead(parts: string[], from: ReadFrom & { recovery: number }, wait: number,
      payload: DocumentPayload | null = null, reportBlock: number | null = from.block) {
    // `#2056`: the failure this retry answers, kept for its recovered report
    // when the resumed read plays. The ticket URL goes before the forgetting.
    // `#2266`: the report names the LISTED block (the server's numbering under
    // its ticket) even where a document `from` seeks in model space.
    const failedEntry = preparedEntry(parts[from.part]!);
    pendingRecoveryReport = { url: failedEntry ? failedEntry.url : null, reason: "lost", block: reportBlock };
    noteReadStop("connection_lost");
    // Every ticket minted before this may be as dead as the one that failed.
    forgetPreparedSpeech();
    // `scrubber-full-width`: the strip stays up through the wait, as through a jump's.
    readRecovering = true;
    // Stopped as a jump stops it: the media keys and the audio output stay with the read.
    readJumping = true;
    try {
      stopReading();
    } finally {
      readJumping = false;
    }
    const ticket = readingTicket;
    const id = parts[0]!;
    pendingRead = id;
    // `#3505`: a reload during a recovery wait reopens where the read was cut off.
    pendingPlace = payload === null ? {
      id, parts: parts.map(String), part: from.part, block: from.block,
      chunk: typeof from.chunk === "number" ? from.chunk : null, paused: from.hold === true,
      heardMs: from.heardMs ?? 0, sentence: from.sentence ?? null,
      channel: deps.selectedChannelId(), voice: readVoiceIdentity(), pace: paceToRead(),
      selectedVoice: selectedVoiceIdentity(), digest: from.digest,
    } : null;
    saveReaderPlace(true);
    if (payload !== null) pendingDocument = payload;
    setReadState("working");
    if (payload === null) deps.eachColumn(deps.renderChannelRows);
    deps.setStatus("Reading aloud was cut off; trying again…");
    if (readRecoveryTimer !== null) clearTimeout(readRecoveryTimer);
    readRecoveryTimer = setTimeout(() => {
      readRecoveryTimer = null;
      if (ticket !== readingTicket || pendingRead !== id) return;
      readJumping = true;
      readJumpPending = true;
      readRecovering = false;
      let attempt;
      try {
        // `#1039 documents-read-parity`: a document is tried again as a document, on a fresh ticket.
        attempt = payload !== null ? readDocument({ ...payload, entry: null }, { ...from, reason: "retry" }) : readAloud(parts, { ...from, reason: "retry" });
      } finally {
        readJumping = false;
      }
      Promise.resolve(attempt).catch(() => {
        if (pendingRead !== null || nowPlaying !== null) return;
        // Not even prepared or fetched (the server still away): another try, while there are tries;
        // after the last, the media keys and the audio output it held go back.
        const wait = recoveryWait(from.recovery);
        if (wait !== null) {
          recoverRead(parts, { ...from, recovery: from.recovery + 1 }, wait, payload, reportBlock);
        } else {
          if (pendingDocument !== null) clearDocumentSurface(pendingDocument);
          releaseMediaSession();
          quietReadAloudContext();
        }
      });
    }, wait);
  }

  function resumeReading() {
    const playing = nowPlaying;
    if (playing === null) { readerIntent.resume(); renderReadTransport(); return; }
    if (!playing.paused) return;
    readerIntent.resume();
    composerHeldRead = false;
    // `#821 voice-page-read-aloud-react`. Carried on: nothing is held, and the light goes on with the read.
    heldSentence = null;
    heldAnchor = null;
    if (heldLightWatch !== null) heldLightWatch.disconnect();
    // `#3505`: a cued return asked for no audio, so this press is the ask — by the same held
    // restart a stale ticket takes, which enters the block at the words heard, scaled into a
    // pace changed meanwhile, and prepares again only where the ticket has ended.
    if (playing.cued === true) {
      restartHeldBlock(playing);
      return;
    }
    // What it was held on has gone (see `heldReadStale`): read the held block again instead of
    // resuming onto a dead URL or a closed context and failing the whole read. A transport that
    // repairs itself (the device voice re-speaks its held chunk) is left to it.
    if (typeof playing.resumeTransport !== "function" && heldReadStale(playing)) {
      restartHeldBlock(playing);
      return;
    }
    nowPlaying = { ...playing, paused: false };
    const held = nowPlaying;
    const heldTicket = readingTicket;
    const audio = held.audio;
    const again = () => {
      // The resume itself was refused (a context a browser closed while held, an element whose
      // source went): the same way back as a stale read, if this is still that very read — the
      // attempt's ticket, not only its row, which a fresh read of it would also match.
      if (nowPlaying !== null && nowPlaying!.id === held.id && !nowPlaying!.paused && readingTicket === heldTicket) {
        restartHeldBlock(nowPlaying);
      }
    };
    if (typeof held.resumeTransport === "function") {
      held.resumeTransport();
    } else if (audio && audio.hearsSpeech === true) {
      if (readAloudContext !== null && typeof readAloudContext.resume === "function") {
        readAloudAudioContext();
        const begun = readAloudContext.resume();
        if (begun && typeof begun.catch === "function") begun.catch(again);
      }
    } else if (audio && typeof audio.play === "function") {
      const begun = audio.play();
      if (begun && typeof begun.catch === "function") begun.catch(again);
    }
    mediaSessionState("playing");
    renderReadSteer();
    showReadingSentence();
  }

  /**
   * The Media Session: a steering wheel's or a headset's previous, next, play and pause reach the
   * read. A browser routes those keys to a page that is playing a MEDIA ELEMENT, and Web Audio is not
   * one, so a silent looping element plays alongside while a read runs (`readAloudKeeper`).
   */
  let readAloudKeeper: HTMLAudioElement | null = null;

  function mediaSessionOf() {
    return typeof deps.browser !== "undefined" && deps.browser && deps.browser.mediaSession ? deps.browser.mediaSession : null;
  }

  function mediaSessionState(state: MediaSessionPlaybackState) {
    const session = mediaSessionOf();
    if (session === null) return;
    try {
      session.playbackState = state;
    } catch (_error) {
      // Informative only.
    }
    readAloudKeeperWanted = state === "playing";
    if (readAloudKeeper !== null) {
      if (state === "playing") {
        const begun = readAloudKeeper.play();
        if (begun && typeof begun.catch === "function") begun.catch(() => {});
      } else {
        readAloudKeeper!.pause();
      }
    }
  }

  /**
   * Inside the tap that starts any read: make the keeper and play it once, which is what lets a
   * phone's browser play it again later, outside a gesture, when the read turns out to have several
   * parts. Nothing without a Media Session.
   */
  function primeReadAloudKeeper() {
    if (mediaSessionOf() === null) return;
    if (readAloudKeeper === null && deps.audioAvailable() && typeof URL !== "undefined" &&
        typeof URL.createObjectURL === "function" && typeof Blob === "function") {
      readAloudKeeper = deps.browserPorts().audio.element(URL.createObjectURL(silentWav()));
      readAloudKeeper.loop = true;
    }
    if (readAloudKeeper === null || readAloudKeeperWanted) return;
    const begun = readAloudKeeper.play();
    const settle = () => {
      if (!readAloudKeeperWanted) readAloudKeeper!.pause();
    };
    if (begun && typeof begun.then === "function") begun.then(settle, () => {});
    else settle();
  }

  /** Whether the keeper should be playing: a read of several parts is. */
  let readAloudKeeperWanted = false;

  /** One second of silence as a WAV, for the keeper: 8 kHz, 8-bit, mono. */
  function silentWav() {
    const rate = 8000;
    const bytes = new Uint8Array(44 + rate);
    const view = new DataView(bytes.buffer);
    const text = (at: number, word: string) => [...word].forEach((c, i) => { bytes[at + i]! = c.charCodeAt(0); });
    text(0, "RIFF"); view.setUint32(4, 36 + rate, true); text(8, "WAVEfmt ");
    view.setUint32(16, 16, true); view.setUint16(20, 1, true); view.setUint16(22, 1, true);
    view.setUint32(24, rate, true); view.setUint32(28, rate, true); view.setUint16(32, 1, true);
    view.setUint16(34, 8, true); text(36, "data"); view.setUint32(40, rate, true);
    bytes.fill(128, 44);
    return new Blob([bytes], { type: "audio/wav" });
  }

  /** Called inside the tap that starts a read: the only moment a browser lets the keeper start. */
  function claimMediaSession() {
    const session = mediaSessionOf();
    if (session === null) return;
    const handle = (action: MediaSessionAction, fn: MediaSessionActionHandler) => {
      try {
        session.setActionHandler(action, fn);
      } catch (_error) {
        // An action this browser does not know.
      }
    };
    handle("previoustrack", () => { stepReading(-1); });
    handle("nexttrack", () => { stepReading(1); });
    handle("pause", () => { pauseReading(); });
    handle("play", () => { resumeReading(); });
    handle("stop", () => { stopReading(); });
    try {
      if (typeof MediaMetadata === "function") {
        const title = nowPlaying !== null && nowPlaying!.kind === "document"
          ? (nowPlaying!.document && nowPlaying!.document.title) || "Reading a document"
          : "Reading a message";
        session.metadata = new MediaMetadata({ title, artist: readAloudLabel });
      }
    } catch (_error) {
      // Metadata is decoration.
    }
    primeReadAloudKeeper();
    mediaSessionState("playing");
  }

  /** Nothing is being read: let the media keys, the lock-screen title and the keeper go. */
  function releaseMediaSession() {
    const session = mediaSessionOf();
    if (session === null) return;
    /** @type {Array<MediaSessionAction>} */
    const actions: MediaSessionAction[] = ["previoustrack", "nexttrack", "pause", "play", "stop"];
    for (const action of actions) {
      try {
        session.setActionHandler(action, null);
      } catch (_error) {
        // An action this browser does not know.
      }
    }
    try {
      session.metadata = null;
    } catch (_error) {
      // Decoration.
    }
    mediaSessionState("none");
  }

  /**
   * Play a read whose parts are prepared (`ready`) or fetched whole (`objectUrls`): the players,
   * one a segment, asked for one ahead and scheduled end to end, with the read's ticket, recovery
   * and failure rules as `readAloud` has always run them. `onEnded` is the read heard to its end:
   * the caller's, because what an ending does is the caller's business. Extracted unchanged from
   * `readAloud` for `#1039 documents-read-parity`, so a document read can play by the same rules.
   */
  async function playPreparedRead(read: {
    id: string; parts: string[]; ticket: number; tapBegan: number; streamed: boolean;
    ready: (PreparedEntry | null)[]; objectUrls: string[]; segments: SpeechSegment[];
    sources: string[]; first: number; recovery: number; hold: boolean; onEnded: () => void;
    kind: "message" | "document"; payload: DocumentPayload | null;
    reason: ReadReason; heardMs: number; sentence?: number | null;
    /** `#3505`: the read's channel, and a cue that asks for no audio until Resume. */
    channel?: string; deferAudio?: boolean; digest?: string | null; selectedVoice?: string;
  }) {
    const { id, parts, ticket, tapBegan, streamed, ready, objectUrls, segments, sources, hold, onEnded, kind, payload, reason } = read;
    const stands = capture();
    if (!stands()) return;
    let { first, heardMs } = read;
    let cuedSentence = read.sentence ?? null;
    // `#2625 vibe-talk-read-aloud-block0-asked-twice`. The re-ask cap: machinery (a resume,
    // a view switch, a retry) may ask one ticket for the same block at most
    // READ_REASK_LIMIT times without a fresh gesture; a gesture asks freely and resets
    // the count. Past the cap the read skips the block instead of asking again.
    // `#3505`: a deferred cue asks for nothing, so it spends none of the cap either — Back
    // and forth through a document mustn't skip the paragraph by the fourth return.
    const deferred = read.deferAudio === true && hold;
    if (!deferred && streamed && segments.length > 0) {
      const gesture = isGestureReason(reason);
      while (first < segments.length) {
        const segment = segments[first]!;
        const entry = ready[segment.part];
        const key = `${entry ? entry.url : sources[first]!}|${segment.block === null ? "" : segment.block}`;
        if (blockAskLedger.ask(key, gesture)) break;
        first += 1;
        // `#3505`: what was heard belonged to the block the cap skipped.
        heardMs = 0;
        cuedSentence = null;
      }
      if (first >= segments.length) {
        // The read really is over, so it stops pretending to be rebuilt
        // before it stops (`#3400`), and the flags that held its place go
        // first (`#3397`). Machinery on a live retained ticket — a held
        // resume, a retry — reaches this cap synchronously inside a jump,
        // and a stop under `readJumping` keeps the paint, both document
        // memories and the strip standing over nothing, while
        // `readJumpPending`/`readRecovering` are why the strip stands at
        // all. The caller's `finally` clearing an already-clear flag is
        // harmless. The ordinary stop then tears down paint, surface and
        // standing document together; the media session and context a
        // jump kept for a restart that isn't coming go even where nothing
        // was playing for the stop to release them from.
        readJumpPending = false;
        readRecovering = false;
        readJumping = false;
        stopReading();
        releaseMediaSession();
        quietReadAloudContext();
        setReadState("ready");
        renderReadSteer();
        deps.setStatus("That read was asked for too many times; tap it to hear it again.");
        return;
      }
    }
    let { recovery } = read;
    const isDocument = kind === "document";
    const clock = readClock();
    // The blocks the read was prepared in travel with it, so a pace change that forgets what was
    // prepared does not take the light off the read in progress.
    const blocks = ready.map((entry) => (entry && entry.blocks) || null);
    const players: TransportPlayer[] = [];
    const started = sources.map(() => false);
    const requestBegan = sources.map((): number | null => null);
    const playInvokedAt = sources.map((): number | null => null);
    const loadedAt = sources.map((): number | null => null);
    const audibleAt = sources.map((): number | null => null);
    const speechAt = sources.map((): number | null => null);
    const timingReported = sources.map(() => false);
    // One report per part, sent once it is audible and either speech has begun or the player cannot
    // tell. `#191 read-aloud-first-lag`: the time to the first loud sample, not only the first frame.
    const reportTiming = (at: number) => {
      if (timingReported[at] || audibleAt[at]! === null) return;
      timingReported[at]! = true;
      const invokedAt = playInvokedAt[at]! === null ? audibleAt[at]! : playInvokedAt[at]!;
      const mediaAt = loadedAt[at]! === null ? audibleAt[at]! : loadedAt[at]!;
      // The bare ticket URL: the selection only routes playback.
      reportSpeechPlayback(ready[segments[at]!.part]!.url, {
        tap_to_play_ms: speechElapsedMs(tapBegan, invokedAt),
        request_to_loaded_ms: speechElapsedMs(requestBegan[at]!, mediaAt),
        loaded_to_playing_ms: speechElapsedMs(mediaAt, audibleAt[at]!),
        tap_to_audible_ms: speechElapsedMs(tapBegan, audibleAt[at]!),
        ...(speechAt[at]! === null ? {} : { tap_to_speech_ms: speechElapsedMs(tapBegan, speechAt[at]!) }),
      }, segments[at]!.block);
    };
    // A fast provider can finish a whole message before the first block is
    // heard. Keep one successor scheduled and one loading. Only the audio
    // clock advances this window. A jump discards at most two future blocks.
    let heardThrough = first;
    const drained = new Set<number>();
    const prefetchAfter = (at: number) => {
      if (streamed && at <= heardThrough + 1 && started[at]! && loadedAt[at]! !== null && at + 1 < sources.length && !players[at + 1]) {
        addPlayer(at + 1);
      }
    };
    // `#548 cloud-read-failures`. Where the voice failed this read, reported under the part's ticket.
    // `#2056`: with the page's judgement — recoverable, retried, given up — for
    // the server's per-day counters.
    const reportFailure = (at: number) => (reason: string, detail: string) => {
      const url = ready[segments[at]!.part] && ready[segments[at]!.part]!.url;
      reportSpeechFailure(url, reason, detail, segments[at]!.block, {
        recoverable: isRecoverableReadFailure(reason),
        retried: segmentRetries.has(at) || recovery > 0,
        outcome: "gave_up",
      });
    };
    // `#2266`: a document segment as the model block/piece it is of, for every
    // restart below that re-enters in model space. Failure REPORTS keep the
    // listed block: the server names stream failures by its own numbering.
    const modelFromSegment = (segment: SpeechSegment): { block: number | null; piece: number } => {
      if (!isDocument || segment.block === null) return { block: segment.block, piece: 0 };
      const listedForPart = blocks[segment.part];
      if (!listedForPart) return { block: segment.block, piece: 0 };
      return documentModelPieceForListed(listedForPart, payload!.kinds, segment.block);
    };
    // `#1039 documents-read-parity`. A cloud failure of either kind, each to its own retry stash.
    const failCloud = (reason: string, detail: unknown, at: number) => {
      if (isDocument) {
        const from = modelFromSegment(segments[at]!);
        cloudDocumentFailed(reason, detail, payload!, from.block, reportFailure(at), from.piece);
      } else cloudReadFailed(reason, detail, parts, reportFailure(at), read.reason === "autoplay");
    };
    // `#1039 documents-read-parity`. The chain's device tail of either kind, from segment `at`.
    const deviceTail = (at: number) => {
      if (!isDocument) return readWithDeviceTail(parts, id, ticket);
      const from = modelFromSegment(segments[at]!);
      return readDocumentWithDeviceTail(payload!, id, ticket, from.block, from.piece);
    };
    // `#548 cloud-read-failures`. A part with no speech arrived READ_NO_SPEECH_MS after its first audio
    // stops the read: silence slower than `drained` can say so. Counted from the first audio of a part
    // that has been started (`maybeGuardSpeech`), never from the request: a cold session or a busy
    // voice may take seconds to answer, which the server's own first-audio limit judges. Held, the
    // wait waits too. An `<audio>` element cannot hear its samples, and is not judged.
    const guarded = sources.map(() => false);
    const maybeGuardSpeech = (at: number) => {
      if (!streamed || guarded[at]! || !started[at] || loadedAt[at]! === null) return;
      guarded[at]! = true;
      guardSpeech(at);
    };
    const guardSpeech = (at: number) => {
      const check = () => {
        const player = players[at]!;
        if ((ticket !== readingTicket || !stands()) || nowPlaying === null || nowPlaying!.id !== id || !player) return;
        if (!("heardSpeech" in player) || player.heardSpeech!()) return;
        if (nowPlaying!.paused) {
          setTimeout(check, READ_NO_SPEECH_MS);
          return;
        }
        // `#1872`: one retry at this segment first — a slow vendor's speech can
        // legitimately follow its first audio by more than the guard allows.
        if (retrySegmentOnce(at)) return;
        failCloud("no_audio", "", at);
      };
      setTimeout(check, READ_NO_SPEECH_MS);
    };
    const startPlayer = (at: number) => {
      started[at]! = true;
      playInvokedAt[at]! = speechTimingNow();
      const begun = players[at]!.play();
      prefetchAfter(at);
      maybeGuardSpeech(at);
      return begun;
    };
    // The next part, once the one before it is all scheduled or has ended. `play()` answers with a
    // promise a browser is allowed to reject, and this one is not awaited by anybody — an unhandled
    // rejection here would take the next part down silently and leave the row lit with nothing
    // coming.
    const startNext = (at: number) => {
      if (started[at]!) return;
      const next = players[at] || addPlayer(at);
      // Still the same row being read, so nothing on screen changes yet: only the player does.
      nowPlaying = { ...nowPlaying!, audio: next };
      const begun = startPlayer(at);
      if (begun && typeof begun.catch === "function") {
        begun.catch(() => {
          // This read's ticket first (`#3469` surfaces review), as every
          // event beside it already asks. A player the forget paused can
          // reject long after a replacement started reading something
          // else, and the device tail or the stop below was then that
          // read's to suffer — a document payload left standing as
          // `nowPlaying` included, though nothing could actually speak.
          if ((ticket !== readingTicket || !stands())) return;
          // `#563 read-aloud-fallback-chain`: the device voice is the
          // chain's last resort when the configured order ends with it.
          if (deviceTail(at)) return;
          stopReading();
          deps.setStatus(isDocument ? "that document could not be played." : "that message could not be played.");
        });
      }
    };
    const addPlayer = (at: number) => {
      requestBegan[at]! = speechTimingNow();
      // `#2625`: the first part of a resumed or carried read plays from what was heard,
      // not from its top; every other part starts whole.
      const audio = streamed ? streamedSpeechPlayer(sources[at]!, clock, at === first ? heardMs : 0) : deps.browserPorts().audio.element(sources[at]!);
      players[at]! = audio;
      // Only the Web Audio player hears its own samples; an `<audio>` element cannot.
      const hearsSpeech = "hearsSpeech" in audio && audio.hearsSpeech === true;
      audio.addEventListener("loadeddata", () => {
        if ((ticket !== readingTicket || !stands()) || loadedAt[at]! !== null) return;
        loadedAt[at]! = speechTimingNow();
        maybeGuardSpeech(at);
        // The next part is asked for as soon as this one has audio: on a provider with one session
        // it queues behind this one there, and is generated the moment this one is.
        prefetchAfter(at);
      });
      // `#376 read-aloud-blocks`. All of this part is scheduled: the next is scheduled to begin where
      // it ends, so the boundary is as long as the next part's audio is late, and no longer.
      audio.addEventListener("drained", () => {
        if ((ticket !== readingTicket || !stands()) || nowPlaying === null || nowPlaying!.id !== id) return;
        // `#540 read-aloud-desktop`. The whole of this part arrived and not one sample of it was speech:
        // the voice answered with silence. Going on raced the light through every block in silence and
        // then archived the message as heard; it stops here, says so, and archives nothing.
        if ("heardSpeech" in audio && !audio.heardSpeech!()) {
          failCloud("silent", "", at);
          return;
        }
        learnSpeakingRate(audio, segments[at]!, blocks);
        drained.add(at);
        if (at <= heardThrough + 1 && at + 1 < sources.length) startNext(at + 1);
      });
      audio.addEventListener("speech", (inMs) => {
        if (!streamed || speechAt[at]! !== null) return;
        speechAt[at]! = speechTimingNow() + Math.max(0, Number(inMs) || 0);
        reportTiming(at);
      });
      audio.addEventListener("playing", () => {
        if ((ticket !== readingTicket || !stands())) return;
        // `#2056`: a read resumed by a retry is playing again: the failure it
        // answers is reported recovered, once, under its old ticket.
        if (recovery > 0 && pendingRecoveryReport !== null) {
          const answered = pendingRecoveryReport;
          pendingRecoveryReport = null;
          reportSpeechFailure(answered.url, answered.reason, "", answered.block, {
            recoverable: true, retried: true, outcome: "recovered",
          });
        }
        // This part is the one being heard now: the highlight moves to it. Only forwards
        // (`#3398 highlighted-paragraph-hold`): one ticket's segments start in order, and a jump,
        // recovery or retry restarts under a new ticket with its target as the first segment, so
        // a late `playing` from an earlier part has nothing to pull the light back to. Its timing
        // below is still recorded.
        if (nowPlaying !== null && nowPlaying!.id === id && at > (nowPlaying!.segment ?? -1)) {
          nowPlaying = { ...nowPlaying!, segment: at, heardMs: 0, heardDone: false, sentence: null };
          showReadingPosition();
        }
        if (audibleAt[at]! !== null || !streamed) return;
        audibleAt[at]! = speechTimingNow();
        if (at > heardThrough) {
          heardThrough = at;
          if (drained.has(at + 1) && at + 2 < sources.length) startNext(at + 2);
          else if (at + 1 < sources.length) prefetchAfter(at + 1);
        }
        if (speechAt[at]! !== null || !hearsSpeech) {
          reportTiming(at);
        } else {
          // Speech has not arrived yet: it usually follows within a second. Not for ever, though.
          setTimeout(() => reportTiming(at), SPEECH_ONSET_WAIT_MS);
        }
      });
      audio.addEventListener("ended", () => {
        // Only if THIS is still the read in progress. The reader may have tapped another message
        // while this was finishing, and archiving on a stale `ended` would file away the wrong one.
        if ((ticket !== readingTicket || !stands()) || nowPlaying === null || nowPlaying!.id !== id) {
          return;
        }
        // A part heard to its end: the read is going again, and a later failure has every try.
        recovery = 0;
        if (at + 1 < sources.length) {
          // A part that was not started when this one drained (an `<audio>` element says no such
          // thing) starts now.
          startNext(at + 1);
          return;
        }
        onEnded();
      });
      audio.addEventListener("error", (why: unknown, detail?: unknown) => {
        if ((ticket !== readingTicket || !stands())) {
          return;
        }
        // `#487 read-aloud-recovery`: the streamed player says why it failed; an `<audio>` element
        // hands an event, which says nothing this can act on.
        const lost = /** @type {unknown} */ (why) === "lost";
        // `#548 cloud-read-failures`: an `<audio>` element hands an Event, which names no reason.
        const reason = typeof why === "string" ? why : "refused";
        const said = typeof detail === "string" ? detail : "";
        // `#434 read-aloud-pause`: a part that fails while the read is HELD (its stream timed out
        // under the pause, its ticket went) does not end the read the reader only paused. It is
        // marked stale, and the resume reads the held block again on a fresh ticket.
        if (nowPlaying !== null && nowPlaying!.paused) {
          nowPlaying = { ...nowPlaying!, stale: true };
          return;
        }
        // The same failure delivered just AFTER a resume (a frozen page delivering it late, a part
        // fetched on resume from a captured URL that died under the hold): repair it the same way
        // rather than ending a read whose only fault is having been paused.
        if (nowPlaying !== null && nowPlaying!.wasHeld && heldReadStale(nowPlaying)) {
          restartHeldBlock(nowPlaying);
          return;
        }
        const giveUpOrTryAgain = () => {
          // `#487 read-aloud-recovery`. A streamed part that fails was most often cut off by the server
          // going away (a restart forgets every ticket it minted) or by its connection dropping: the read
          // is started again from that part on fresh tickets, a few times, before it is given up. A part
          // fetched ahead that fails while the one before it is still heard starts the read again from
          // the one being heard, so nothing is skipped.
          // `#1872`: a truncated or undecodable body gets its one retry at this
          // segment before any of the below: an aborted prefetch produces one
          // without the vendor being at fault. `#2056`: the retryable classes
          // are one named policy (`isRecoverableReadFailure`); `lost` goes to
          // the recovery schedule below instead of the segment retry.
          if (streamed && reason !== "lost" && isRecoverableReadFailure(reason) && retrySegmentOnce(at)) return;
          const wait = streamed && lost ? recoveryWait(recovery) : null;
          if (wait !== null) {
            const heard = nowPlaying !== null && nowPlaying!.id === id && !started[at] ? nowPlaying!.segment! : at;
            const segment = segments[heard] || segments[at]!;
            // `#2266`: a document recovery seeks in model space; its failure
            // report still names the listed block under the old ticket.
            const from = modelFromSegment(segment);
            recoverRead(parts,
              { part: segment.part, block: from.block, piece: from.piece, recovery: recovery + 1, digest: read.digest },
              wait, payload, segment.block);
            return;
          }
          // `#487`: and what was prepared before a lost part with it, so the next tap prepares again
          // rather than playing another URL as dead as this one.
          if (streamed && lost) forgetPreparedSpeech();
          // `#548 cloud-read-failures`. The voice's reason, in short words, and the device voice offered.
          if (streamed) {
            failCloud(reason, said, at);
            return;
          }
          stopReading();
          deps.setStatus("that message could not be played.");
        };
        // `#548 cloud-read-failures`. Cut off, the read may have been failed by the voice, naming why
        // (speech access denied, say), which another try would only repeat: the server kept why under
        // the ticket (`speechStreamFailure`), and is asked first. A dropped connection or a restarted
        // server has nothing kept, and the read is tried again as before.
        // An `<audio>` element's failure says nothing either, and is asked about the same way.
        // So is a refusal with no reason in it: a tunnel puts its own page in place of the server's.
        if (streamed && (lost || typeof why !== "string" || (reason === "refused" && said === ""))) {
          const entry = ready[segments[at]!.part]!;
          speechStreamFailure(entry && entry.url, segments[at]!.block).then((reason) => {
            if ((ticket !== readingTicket || !stands())) return;
            if (reason) {
              failCloud("refused", reason, at);
              return;
            }
            giveUpOrTryAgain();
          });
          return;
        }
        // `#563 read-aloud-fallback-chain`: when the configured order ends
        // with the device voice, it takes these parts now instead of the
        // read stopping; without it, the cloud failure flow decides
        // (offer the device voice, try again, give up).
        if (deviceTail(at)) return;
        giveUpOrTryAgain();
      });
      return audio;
    };
    if (deferred) {
      // `#3505 reader-exact-resume`. The cue's player holds no audio and has asked for none:
      // a streamed player's construction is the fetch, and the whole-message route's blob is
      // the vendor's work done, so neither may stand here for a reader who may never resume.
      // The strip, the paragraph and the sentence light need only the prepared blocks, and
      // Resume rebuilds the read by the held restart (`resumeReading`). One placeholder at
      // the standing segment answers the transport exactly as a player with nothing arrived
      // does — no timeline, a quiet clock, nothing to stop.
      players[first] = {
        pause: () => quietReadAloudContext(true),
        play: () => Promise.resolve(),
        addEventListener: () => {},
        timeline: () => ({ startsAt: null, endsAt: 0, finished: false, gaps: [] }),
      };
    } else if (streamed) {
      addPlayer(first);
    } else {
      sources.forEach((_source, at) => addPlayer(at));
    }
    // The same array the players are added to, so a stop reaches a part requested later.
    // `streamed` and the tickets as captured travel with it: a held read's unplayed parts play
    // from THESE URLs, not from whatever is prepared by resume time, so a resume after a long
    // pause checks these deadlines (`heldReadStale`, `#434`).
    const tickets = ready.map((entry) => (entry && entry.until ? { url: entry.url, until: entry.until } : null));
    nowPlaying = { id, kind, ...(payload !== null ? { document: payload } : {}),
      audio: players[first]!, urls: objectUrls, players, parts, segments, segment: first, blocks, streamed, tickets, paused: false,
      heardMs, heardDone: false, sentence: cuedSentence, playback: "audio",
      channel: read.channel || deps.selectedChannelId(), voice: readVoiceIdentity("audio"),
      selectedVoice: read.selectedVoice ?? selectedVoiceIdentity(), digest: read.digest ?? null,
      pace: paceToRead(), cued: deferred };
    // `#2058`: the real read has taken over from the jump's optimistic paint.
    jumpPaint = null;
    if (pendingDocument === payload) pendingDocument = null;
    setReadState("ready");
    // `#2527 read-start-follow-after-reader-scroll`: decided BEFORE the redraw below. A reader who
    // scrolled between pressing Read and this start keeps where they scrolled: following is paused
    // for this read, so the redraw (the row being read opening up, out of their view) is held on
    // the reader's place (`readFollowing` is false) instead of left for a follow that will not come.
    // `#3416`: an advance cued held is still a fresh start, so it lands where it will say.
    const freshStart = !isDocument && first === 0 && recovery === 0 && (!hold || pendingAdvance);
    const readerScrolledAtStart = startScroll.close(id);
    if (freshStart && readerScrolledAtStart) followPause.pause(id);
    // A document read lights no channel row: there is none of it to redraw.
    if (!isDocument) deps.eachColumn(deps.renderChannelRows);
    renderReadSteer();
    // `#1330 doc-read-highlight`: the first block is the surface's to light from the start.
    if (isDocument) showDocumentBlock();
    if (segments.length > 1) {
      claimMediaSession();
      // A document has no drawn sentence to light (`#1039 documents-read-parity`).
      if (!isDocument) showReadingSentence();
    } else {
      releaseMediaSession();
      // `#3505`: one block ticks for its kept place alone, lighting no sentence.
      if (!isDocument) showReadingSentence();
    }
    saveReaderPlace(true);
    // `#1588`: a fresh read starting (autoplay's next message included) brings its row
    // into the band — after the redraw above, whose scroll-keeping would otherwise
    // undo it. A step, jump or recovery restart (first/recovery/hold) is the reader's
    // own move: following there would pull a scrolled-away reader back and drop the
    // jump-to-reading chip (`#837`).
    // `#2527`: a reader who scrolled between pressing Read and this start keeps where they
    // scrolled (paused above): their act is the latest, so the start-follow stands down, as a
    // scroll while playing pauses it (`#1587`), back when the light is in the band again, at the
    // next read, or with the jump-to-reading chip.
    if (freshStart && !readerScrolledAtStart) {
      // `#2721 vibe-talk-autoplay-advance-top-aligned`: EVERY advance lands top-aligned
      // through the one target landing (`landReadStart`), reverse included (`#3220`); a
      // manual fresh start keeps its centred or tall-row behaviour there too.
      const advanceStart = pendingAdvance;
      pendingAdvance = false;
      landReadStart(id, advanceStart);
    }
    const begun = deferred ? Promise.resolve() : startPlayer(first);
    // A jump made while held cues this block up held (`#434 read-aloud-pause`): the hold lands in
    // the same tick the player starts, before a streamed part's cushion or an element's first
    // sound can be heard.
    if (hold || readerIntent.held()) {
      pauseReading();
      // `#3505`: a held cue lights the sentence it stands in before any audio arrives to
      // time one by. Without this a reload showed the paragraph and not the sentence, and
      // the light only came when Resume started the clock.
      const cued = nowPlaying;
      const segment = cued !== null && cued.segments ? cued.segments[cued.segment || 0] : undefined;
      if (cued !== null && cued.kind !== "document" && segment && segment.block !== null &&
          typeof cued.sentence === "number" && (cued.segments?.length ?? 0) > 1) {
        const lit = litRowsFor(cued.parts, segment);
        if (lit.length > 0) {
          lightSentence(cued, segment, lit, lit[0]!.sentences, cued.sentence, false);
          // React and the held-light watch answer for that sentence too, not for the whole
          // paragraph a pause before the audio arrived could only name.
          if (litSentenceText !== "") {
            heldSentence = { id: cued.parts[segment.part] ?? cued.id, text: litSentenceText,
              box: heldSentence?.box ?? null };
            watchHeldLight();
          }
        }
      }
    }
    await begun;
  }

  /**
   * Read one ROW aloud, and archive everything in it when the audio finishes.
   *
   * Tapping the message that is already playing STOPS it, so the same gesture is its own cancel and
   * the reader is never stuck listening to something they have finished with.
   *
   * A COMBINED ROW IS READ WHOLE, in parts, in order. The server speaks one Discord message per
   * request — it reads the message's OWN text and will not be handed a string, which is what stops
   * this route from becoming a way to spend the operator's vendor balance on anything at all — so a
   * row of two messages is two requests played back to back. Buffered parts are all fetched before
   * any is played: a gap in the middle of what the reader hears as one message, while the second
   * half is synthesised, is exactly the seam this feature exists to remove. A streamed part is
   * requested as soon as the one before it has audio, which queues it behind that part on the
   * server's session in order, and generation keeps ahead of playback.
   *
   * @param {Array<string>} ids the row's Discord ids, oldest first.
   */
  async function readAloud(ids: string[], from: ReadFrom | null = null, askedReason?: ReadReason) {
    const tapBegan = speechTimingNow();
    const parts = ids.map(String);
    // The read's identity is its first message, and `#3416` a row answers for it wherever
    // in the row it stands (`rowHoldsRead`): autoplay may begin at a grouped row's unread
    // half, whose row still names the archived first message in `data-id`.
    const id = parts[0]!;
    // A SECOND TAP IS AN ABORT, whether or not the audio has started. Pending counts: the wait is
    // where a mis-tap is noticed — the message is long, the reader realises they did not want it,
    // and the only thing they can do is tap the thing they just tapped. Checking `nowPlaying` alone
    // made that start a SECOND read instead of cancelling the first.
    //
    // `#376 read-aloud-blocks`. Not a JUMP: `from` moves a read to another of its blocks.
    // `#3416`: a tap on the whole grouped row is a tap on the read standing in it, even
    // where the read began at a later part, so it stops rather than starting the rest.
    const already = from === null && ((nowPlaying !== null && nowPlaying!.parts.some((part) => parts.includes(part))) ||
      (pendingRead !== null && parts.includes(pendingRead)));
    // `#2056`: a new read taking the floor from one in flight is a supersede;
    // stopping the read already playing is the reader's own stop.
    noteReadStop(already || (nowPlaying === null && pendingRead === null) ? "user_stop" : "superseded");
    // Also cancels anything still being fetched, so a double tap cannot end in two players.
    stopReading();
    if (already || parts.length === 0) {
      return;
    }
    const channel = deps.selectedChannelId();
    if (!channel) {
      return;
    }
    // `#3416`: an advance cued held carries a `from` for its hold and is fresh all the same.
    const fresh = from === null || from.advance === true;
    // `#2527`: from the press on, a scroll of the reader's own cancels this read's start-follow.
    if (fresh) watchStartScroll(id);
    // `#3220`: this read is the reader's (or the banner's) next move, so no earlier offer stands.
    if (fresh) deps.freshReadStarted?.();
    // `#2721`: only an autoplay advance lands top-aligned.
    pendingAdvance = askedReason === "autoplay" && fresh;
    const stands = capture();
    if (!stands()) return;
    const ticket = readingTicket;
    // BEFORE the await, and this is the point: everything below is remote, and the reader is owed an
    // answer now rather than when ElevenLabs is finished.
    pendingRead = id;
    // `#3505`: this read is the reader's latest move, and its place is written before the
    // audio is — a page taken during the fetch reopens on what was asked for, held where the
    // reader had held it.
    readerRestoreDone = true;
    // The digest is taken here, where the read starts, and then carried unchanged. The
    // prepared blocks a cloud read plays name kinds and character counts rather than
    // their text, so the messages as they stand at the ask are the closest words the page
    // can name; what matters is that a tick minutes later never renames them. A rebuild
    // of the same read — a jump, a recovery, a restore already judged — passes its own.
    const digest = from?.digest !== undefined ? from.digest : readerDigestOf(parts);
    const selectedVoice = from?.selectedVoice ?? selectedVoiceIdentity();
    const deviceVoice = from?.deviceVoice === true;
    pendingPlace = {
      id, parts, part: from?.part ?? 0, block: from?.block ?? null,
      chunk: typeof from?.chunk === "number" ? from.chunk : null,
      paused: from?.hold === true, heardMs: from?.heardMs ?? 0,
      heardDone: from?.skipHeard === true, sentence: from?.sentence ?? null,
      channel, voice: deviceVoice ? readVoiceIdentity("browser") : readVoiceIdentity(),
      selectedVoice, digest, pace: paceToRead(),
    };
    saveReaderPlace(true);
    setReadState("working");
    // In both columns: the row asked for may be in either. `#229 desktop-two-column`.
    deps.eachColumn(deps.renderChannelRows);
    if (deviceVoice || readAloudPlayback !== "audio") {
      try {
        if (!deviceVoice && readAloudPlayback !== "browser") throw new Error("This speech playback method is not supported by this page.");
        readWithBrowserSpeech(parts, id, ticket, null,
          { ...(from ?? { part: 0, block: null }), digest, selectedVoice });
        pendingAdvance = false;
      } catch (error) {
        if ((ticket === readingTicket && stands())) {
          stopReading();
          setReadState("failed");
          deps.setStatus((error as Error).message);
        }
        throw error;
      }
      return;
    }
    // Still inside the tap, before anything is awaited: the only moment a browser lets audio start.
    readAloudAudioContext();
    primeReadAloudKeeper();
    // `#376 read-aloud-blocks`. A read in blocks asks for its last block minutes after the tap, so a
    // ticket with little life left is prepared again now rather than failing part-way through.
    for (const part of parts) {
      const entry = preparedEntry(part);
      if (entry && entry.blocks && ticketTooShortForBlocks(entry, speechDeadlineNow())) preparedSpeech.forget(part);
    }
    // THE FAST PATH, and the whole point of preparing: every part already has a URL that streams, so
    // there is nothing to fetch and nothing to wait for. The player is handed the URL and the browser
    // starts playing against a response the server is still writing.
    // `#290 speech-ticket-refresh`: a URL whose ticket has ended is not ready, and is prepared again below.
    let ready = parts.map((part) => preparedEntry(part));
    let streamed = ready.every((entry) => entry && typeof entry.url === "string" && entry.url.length > 0);
    // Turning Read on starts preparing the whole screen in the background. A tap that comes before
    // that reaches this row does NOT wait for it: it prepares this row alone and reads it, and the
    // batch for the rest carries on behind. `#191 read-aloud-first-lag`.
    if (!streamed) {
      // Asked once more where the answer left a message out: the server gives up on a slow lookup
      // but lets it land behind the answer. The slower route has no blocks, so its read lights no
      // sentence and cannot be stepped.
      for (let tries = 0; !streamed && tries < 2; tries += 1) {
        const answered = await prepareSpeechFor(parts);
        if ((ticket !== readingTicket || !stands())) return;
        ready = parts.map((part) => preparedEntry(part));
        streamed = ready.every((entry) => entry && typeof entry.url === "string" && entry.url.length > 0);
        if (!answered) break;
      }
      if (!stands()) return;
      deps.guardQuietly(prepareSpeech)();
      if (!stands()) return;
    }
    // `#3505`: a deferred cue buys no audio on either route. Preparing above is free and
    // names the blocks; the whole-message blob below is the vendor's work, and Resume's
    // restart is what asks for it, preparing again first as any held restart does.
    const deferred = from?.deferAudio === true && from.hold === true;
    let blobs;
    if (streamed || deferred) {
      blobs = null;
    } else {
    try {
      blobs = await Promise.all(parts.map((part) => fetchSpeech(channel, part)));
    } catch (error) {
      if ((ticket === readingTicket && stands())) {
        pendingRead = null;
        setReadState("failed");
        deps.eachColumn(deps.renderChannelRows);
        // BOTH places, and this one is why it is caught here at all: `guardQuietly` puts the reason in
        // the standing error panel, which is right for a background failure and wrong for a tap. The
        // reader touched a specific message and is waiting to hear it; the answer belongs on the line
        // under their thumb as well. Rethrown, so the panel still gets it. Inside the ticket check
        // (`#3469` fold): a read another tap replaced, or one the forget already stopped, isn't
        // anybody's failure to word, and the line used to stand over whatever came next.
        deps.setStatus(`could not read that message aloud: ${(error as Error).message}`);
      }
      throw error;
    }
    }
    // THE TICKET CHECK, and it is the whole fix. Anything that happened while this was in flight --
    // another tap, a stop, leaving the view -- has already moved the ticket on, and this audio is
    // something nobody is waiting for any more. Dropped before a player exists, because a player
    // that exists is a player that can be heard.
    if ((ticket !== readingTicket || !stands())) {
      return;
    }
    // The wait is over: it is being READ now, not merely asked for.
    pendingRead = null;
    // `objectUrls` is what has to be REVOKED later, and a streamed URL is not one of them: it belongs
    // to the server and revoking it would be meaningless. Keeping the two apart is what stops the
    // cleanup either leaking blobs or throwing on something it does not own.
    const objectUrls = streamed || deferred ? [] : blobs!.map((blob) => URL.createObjectURL(blob));
    const selection = speechSelection();
    // `#376 read-aloud-blocks`. What is played, in order: every block of every message in the row, or
    // the whole message where it is one block or was not prepared in blocks.
    const segments = streamed ? speechSegments(ready) : parts.map((_part, part) => ({ part, block: null }));
    // `#2625 vibe-talk-read-aloud-block0-asked-twice`. Why this read asks, named on every
    // request it makes, so the server's log can tell the reader's gesture from the page's
    // own machinery (a resume, a view switch, a retry).
    const reason: ReadReason = from?.reason ?? askedReason ?? (from !== null && from.recovery ? "retry" : "tap");
    const sources = streamed
      ? segments.map((segment) => `${ready[segment.part]!.url}?selection=${selection}` +
        (segment.block === null ? "" : `&block=${segment.block}`) + `&reason=${reason}`)
      : deferred ? segments.map(() => "") : objectUrls;
    // `#3505 reader-exact-resume`: a read preparation couldn't cut into blocks has no
    // inside to resume from, so a cue (or a carry naming a block) stands at the message's
    // start with nothing heard. Keeping the collapsed whole parts beside the old
    // block-relative offset was worse than either: Resume's preparation succeeding then
    // dropped a paragraph's heard time into the first paragraph, and its blob failing
    // again dropped the same offset into the whole message. An unstreamed read reopens at
    // its message, as the issue promises.
    const collapsed = !streamed && (deferred || (from !== null && from.block !== null));
    // Where this read starts: the block a jump asked for, else the first.
    let first = collapsed || from === null ? 0 : Math.max(0, segments.findIndex((segment) =>
      segment.part === from.part && (from.block === null || segment.block === null || segment.block >= from.block)));
    // `#2625`: a carried read whose block was heard whole starts at the next one — that
    // block is not asked for again. Nothing unheard left: the read is simply over.
    let heardMs = collapsed ? 0 : from?.heardMs ?? 0;
    let sentence = collapsed ? null : from?.sentence ?? null;
    if (!collapsed && from?.skipHeard && first >= 0) {
      if (first + 1 < segments.length) {
        first += 1;
        // `#3505`: what was heard was the paragraph just skipped, whole. Carrying its heard
        // time into the next one dropped that paragraph entire.
        heardMs = 0;
        sentence = null;
      } else { clearReaderPlace(); pendingPlace = null; setReadState("ready"); return; }
    }
    // `#487 read-aloud-recovery`. How many times this read has been started again after a part failed
    // on the way, since a part last played to its end.
    const recovery = from !== null && Number.isInteger(from.recovery) ? from.recovery! : 0;
    await playPreparedRead({
      id, parts, ticket, tapBegan, streamed, ready, objectUrls, segments, sources, first, recovery,
      reason, heardMs, sentence, channel, deferAudio: deferred, digest, selectedVoice,
      kind: "message", payload: null,
      // A jump made while held cues its block up held (`#434 read-aloud-pause`).
      hold: from !== null && from.hold === true,
      onEnded: () => {
        // `#2623`: this read, heard to its end, is kept for Back before anything goes on.
        rememberFinished(parts, segments, undefined);
        // `#886 voice-page-autoplay`: what reads next is found before the archive can redraw the list.
        const next = deps.nextAfterRead ? deps.nextAfterRead(parts) : null;
        endReadGoingOn(next !== null);
        // EVERY constituent. A row read to the end is a row the reader has heard all of, and
        // archiving only the first would leave its own tail in the queue.
        // The read's own capture, held since it started, asked on
        // both sides of the archive: the stop's redraw may already
        // have forgotten, and the archive itself may, which is what
        // `goOnAfterRead`'s ask covers before autoplay marks
        // anything under the replacement.
        if (!stands()) return;
        goOnAfterRead(next, deps.guardQuietly(() => deps.dismissMessages({ messages: parts }))(), parts, stands);
      },
    });
  }

  /**
   * `#1039 documents-read-parity`. Read one DOCUMENT aloud, by the same one-voice-at-a-time rules
   * as a message (`readAloud`, whose prologue this mirrors): a second ask for the document already
   * playing or pending stops it, every await is ticket-checked, and the device voice speaks
   * synchronously inside the call. The document is ONE part, `doc:` and its key, read a block at a
   * time from its `texts` (device) or its prepared entry's blocks (cloud).
   *
   * What a document read never does: ask after a channel, a row or reading mode; prepare or fetch
   * channel speech; or, heard to its end, archive anything or go on to anything. Its payload rides
   * on the read (`Playing.document`), so a jump, a held restart and a recovery rebuild it from the
   * read alone. Nothing calls this yet: the documents view wires it in a later stage.
   */
  async function readDocument(
    doc: { key: string; title?: string; texts: readonly string[]; kinds?: readonly string[]; sections?: readonly number[]; entry?: PreparedEntry | null; onReadingBlock?: DocumentReadingBlock; onReact?: (block: number, text: string) => unknown; reader?: boolean },
    from: ReadFrom | null = null
  ) {
    const tapBegan = speechTimingNow();
    const key = String(doc.key);
    const id = `doc:${key}`;
    const parts = [id];
    // `#2266` step D: a seek inside the document already standing is a
    // jump, not a restart — the retained entry plays again from the new
    // place, a held read cues held, and the paint lands at once. A jump's
    // own rebuild re-enters here under `readJumping` and takes the
    // ordinary path below; a read still preparing is superseded as today.
    if (from !== null && from.block !== null && !readJumping && pendingRead === null) {
      const standing = effectivePlaying();
      if (standing !== null && standing.kind === "document" && standing.id === id && standing.document) {
        const target = segmentOfModelBlock(standing, from.block, fromPiece(from, doc.texts));
        if (target !== -1 && jumpReading(target)) return;
      }
    }
    const already = from === null && ((nowPlaying !== null && nowPlaying!.id === id) || pendingRead === id);
    // `#3397`: a seek inside the document a wait is holding isn't a
    // read ending. Keeping its surface through this stop is the whole
    // point of the guard — a second cell click during a reprepare or a
    // recovery wait used to blank the navigator until takeover. The
    // toggle-off, a message and another document still clear it.
    const keptSurface = !already && from !== null && from.block !== null
      && pendingDocument !== null && pendingDocument.key === key ? pendingDocument : null;
    if (keptSurface !== null) pendingDocument = null;
    // Assembly: the standing memory (`#3400`) would report the same null
    // the pending guard exists to prevent, so a kept surface hides both
    // memories through its own stop and gets both back.
    const keptStanding = keptSurface !== null && standingDocument !== null
      && standingDocument.key === key ? standingDocument : null;
    if (keptStanding !== null) standingDocument = null;
    noteReadStop(already || (nowPlaying === null && pendingRead === null) ? "user_stop" : "superseded");
    stopReading();
    if (keptSurface !== null) pendingDocument = keptSurface;
    if (keptStanding !== null) { standingDocument = keptStanding; renderStripSlot(); }
    if (already) {
      return;
    }
    // `#3220`: a document is a fresh read too, and it leaves no channel offer standing under it.
    if (from === null) deps.freshReadStarted?.();
    const stands = capture();
    if (!stands()) return;
    const ticket = readingTicket;
    pendingRead = id;
    setReadState("working");
    const payload: DocumentPayload = { key, title: doc.title, entry: doc.entry ?? null, texts: doc.texts,
      ...(doc.kinds ? { kinds: doc.kinds } : {}),
      ...(doc.sections ? { sections: doc.sections } : {}),
      ...(doc.onReadingBlock ? { onReadingBlock: doc.onReadingBlock } : {}),
      ...(doc.onReact ? { onReact: doc.onReact } : {}),
      // `#3400`: carried through every rebuild, since a jump and a recovery
      // re-enter here with the retained payload and this whitening is whole.
      ...(doc.reader ? { reader: true } : {}) };
    standingDocument = payload;
    renderStripSlot();
    pendingDocument = payload;
    if (readAloudPlayback !== "audio") {
      try {
        if (readAloudPlayback !== "browser") throw new Error("This speech playback method is not supported by this page.");
        readWithBrowserSpeech(parts, id, ticket, { payload, from });
      } catch (error) {
        if ((ticket === readingTicket && stands())) {
          stopReading();
          if (pendingDocument === payload) clearDocumentSurface(payload);
          setReadState("failed");
          deps.setStatus((error as Error).message);
        }
        throw error;
      }
      return;
    }
    // Still inside the gesture, before anything is awaited: the only moment a browser lets audio start.
    readAloudAudioContext();
    primeReadAloudKeeper();
    let entry = payload.entry;
    if (entry !== null && ticketEnded(entry, speechDeadlineNow())) entry = null;
    if (entry === null) {
      try {
        entry = await prepareDocumentSpeech(key);
      } catch (error) {
        if ((ticket !== readingTicket || !stands())) return;
        cloudDocumentFailed("refused", (error as Error).message, payload, from ? from.block : null, null, from ? fromPiece(from, payload.texts) : 0);
        return;
      }
      if ((ticket !== readingTicket || !stands())) return;
    }
    payload.entry = entry;
    const ready: (PreparedEntry | null)[] = [entry];
    const segments = speechSegments(ready);
    if (segments.length === 0) {
      cloudDocumentFailed("refused", "that document has nothing to read", payload, from ? from.block : null, null, from ? fromPiece(from, payload.texts) : 0);
      return;
    }
    pendingRead = null;
    const selection = speechSelection();
    // `#2625`: why this read asks, named on its requests as a message read names it.
    const reason: ReadReason = from?.reason ?? (from !== null && from.recovery ? "retry" : "tap");
    const sources = segments.map((segment) => `${entry!.url}?selection=${selection}` +
      (segment.block === null ? "" : `&block=${segment.block}`) + `&reason=${reason}`);
    // `#2266`: `from.block` is the caller's model block; map it to a prepared
    // piece here, the inverse of reporting, and never compare the two spaces.
    // A target past the last spoken piece clamps to the last segment.
    const target = from !== null && from.block !== null
      ? documentListedBlockForModel(entry.blocks ?? [], payload.kinds, from.block, fromPiece(from, payload.texts))
      : null;
    let first = 0;
    if (from !== null) {
      const found = segments.findIndex((segment) =>
        segment.part === from.part
        && (target === null || segment.block === null || segment.block >= target));
      first = found === -1 ? segments.length - 1 : found;
    }
    const recovery = from !== null && Number.isInteger(from.recovery) ? from.recovery! : 0;
    await playPreparedRead({
      id, parts, ticket, tapBegan, streamed: true, ready, objectUrls: [], segments, sources, first, recovery,
      reason, heardMs: from?.heardMs ?? 0,
      kind: "document", payload,
      hold: from !== null && from.hold === true,
      onEnded: () => {
        endReadGoingOn(false);
        setReadState("ready");
      },
    });
  }
  return {
  initializeReadSteerOffset,
  browserSpeechVoice,
  get preparedSpeech() { return preparedSpeech; },
  get readAloudContext() { return readAloudContext; },
  get readSpeed() { return readSpeed; }, set readSpeed(value: typeof readSpeed) { readSpeed = value; },
  get devicePacing() { return devicePacing; }, set devicePacing(value: typeof devicePacing) { devicePacing = value; },
  applyReadSpeed,
  stepReadSpeed,
  commitReadSpeedBox,
  storedReadSpeed,
  get readingMode() { return readingMode; }, set readingMode(value: typeof readingMode) { readingMode = value; },
  get readAloudPlayback() { return readAloudPlayback; }, set readAloudPlayback(value: typeof readAloudPlayback) { readAloudPlayback = value; },
  get readAloudLabel() { return readAloudLabel; }, set readAloudLabel(value: typeof readAloudLabel) { readAloudLabel = value; },
  READ_AUDIO_SOURCE_KEY,
  get agentReadAloud() { return agentReadAloud; }, set agentReadAloud(value: typeof agentReadAloud) { agentReadAloud = value; },
  get readAudioSource() { return readAudioSource; }, set readAudioSource(value: typeof readAudioSource) { readAudioSource = value; },
  storedReadAudioSource,
  WIT_VOICE_KEY,
  get witReadAloud() { return witReadAloud; }, set witReadAloud(value: typeof witReadAloud) { witReadAloud = value; },
  get witVoice() { return witVoice; },
  get chainDeviceTail() { return chainDeviceTail; }, set chainDeviceTail(value: typeof chainDeviceTail) { chainDeviceTail = value; },
  storedWitVoice,
  setWitVoice,
  loadWitVoices,
  setReadAudioSource,
  browserSpeechProblem,
  readCardAloud,
  markReadingCard,
  paintReadingCards,
  prepareSpeech,
  forgetPreparedSpeech,
  get nowPlaying() { return nowPlaying; }, set nowPlaying(value: typeof nowPlaying) { nowPlaying = value; },
  get pendingRead() { return pendingRead; }, set pendingRead(value: typeof pendingRead) { pendingRead = value; },
  get readState() { return readState; }, set readState(value: typeof readState) { readState = value; },
  setReadState,
  stopReading,
  /**
   * The credential went (`#3469` review, widened in its fold). Stopping
   * isn't enough on its own: a prepared ticket is a capability URL for a
   * row that token read, and a standing document payload holds its whole
   * text, so both go with the read.
   *
   * Preparation is cancelled rather than its tickets merely cleared, since
   * clearing the map alone left `preparedGeneration` where it was. One
   * worker's group threw stale while the others — rejection stops nobody —
   * shifted the next group and minted tickets for the old screen's ids
   * under the replacement, then put them back into the map just cleared.
   * `forgetPreparedSpeech` moves the generation the workers check before
   * and after every group and aborts the background batch besides. What the
   * page can't do is revoke anything on the server: a ticket minted before
   * the credential went stays playable there for its ten minutes
   * (`TICKET_TTL`), a named residual, because binding tickets to a
   * credential is server work with its own questions about rotation.
   *
   * The device-voice offer goes too, both slots of it. Browser speech needs
   * no token at all, so the standing button read a whole document from the
   * payload in memory after a sign-out. Only the button hides, though: the
   * forget often runs inside the refusal the caller is about to report, and
   * clearing the error here would erase the words that report is made of.
   *
   * A shelved reader goes whole, too (`#3505` beside `#3469`). The stop only
   * clears the kept place where a message read is standing or pending, since
   * a stop with nothing standing mustn't erase a place the page hasn't judged
   * yet — and the ordinary accident the shelve exists for leaves exactly
   * nothing standing, with its message ids, digest and exact place in memory
   * and in both storages. The identity check would keep another credential
   * from cueing it, but retention isn't the forget's to leave behind. The
   * restore latches go back with it: a place the replacement legitimately
   * keeps has to wait for its own voice and its own channel reading, and a
   * `readerRestoreDone` the old credential's mismatch latched mustn't lose
   * it if the same token comes back in this page.
   */
  forgetSpeech() {
    stopReading();
    clearReaderPlace();
    readerRestoreDone = false;
    readerChannelReadLanded = false;
    readVoiceKnown = false;
    forgetPreparedSpeech();
    deviceRetryParts = null;
    deviceRetryDocument = null;
    deps.el("read-on-device").hidden = true;
    pendingDocument = null;
    standingDocument = null;
    readingMode = false;
  },
  get readStopLog() { return readStopLog.slice(); },
  readerSnapshot,
  resumeReader,
  tryRestoreReader,
  readerRowsLanded,
  shelveReader,
  shelveReaderCarry,
  saveReaderPlace,
  readOnDevice,
  readAloudAudioContext,
  quietReadAloudContext,
  preparedBlocksOf,
  markReadingBlock,
  readingLabel,
  placeReadSteer,
  moveReadSteer,
  onReadGripDown,
  onReadGripMove,
  onReadGripUp,
  onReadGripKey,
  initializeReadSteerWidth,
  onReadResizeDown,
  onReadResizeMove,
  onReadResizeUp,
  onReadResizeKey,
  setReadSteerWidth,
  jumpReading,
  stepReading,
  stepSection,
  renderReadTransport,
  readInProgress,
  readFollowing,
  toggleReadingPaused,
  pauseForComposer,
  resumeComposerHeldRead,
  reactToHeldSentence,
  readingRowsShown,
  jumpToReadingTall,
  get heldSentence() { return heldSentence; },
  readAloud,
  readDocument
  };
}
export type ReadAloud = ReturnType<typeof createReadAloud>;
