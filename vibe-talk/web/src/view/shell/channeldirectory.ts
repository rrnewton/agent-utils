// What to call a channel, the channels grouped by service, the bar's picker and the active
// channel remembered (`#624 voice-page-modularity`, moved from the legacy script). Words and
// order are as they were in the script. What the server said is core/channels'
// `createChannelDirectory`, made in the script and handed in; Settings' boxes stay there too.

import type { ChannelInfo, ProviderDescription } from "../../contract/index.ts";
import { channelsAlphabetical } from "../../foundation/index.ts";
/** The directory of channels and services, as this owner uses it (core/channels `ChannelDirectory`). */
export interface DirectoryLike {
  providerName(): string;
  learnProviders(providers: unknown): ProviderDescription[];
  providerOf(id: unknown): ProviderDescription | null;
  providers(): Map<string, ProviderDescription>;
  channels(): ChannelInfo[];
  /** The adopted list's ids, or null until a list has landed at all (`#3417`, `#3418`). */
  channelIds(): string[] | null;
  known(id: unknown): ChannelInfo | null;
  capabilities(): unknown;
  setChannels(channels: ChannelInfo[]): void;
  setHidden(channels: ChannelInfo[]): void;
}

/** Settings' channel box and browser, as this owner uses them. */
export interface ChannelBoxes {
  fillServiceSelect(): void;
  fillSettingsSelect(): void;
  renderHiddenChannels(): void;
}

/** What naming and grouping a channel asks of the page. */
export interface ChannelDirectoryViewDependencies {
  directory(): DirectoryLike;
  activeChannelKey: string;
  el(id: string): HTMLElement;
  selectedChannelId(): string;
  selectionOwner(): {
    selectChannel(id: string): void;
    subscribe?(listener: (snapshot: { readonly channelId: string }) => void): () => void;
  };
  /** `#3418 hide-channel`. Which channels the owner hid from this picker. */
  pickerHidden: { ids(): ReadonlySet<string>; hidden(id: unknown): boolean };
  renderLiveState(): void;
  keepWindowItem(key: string, value: string | null): void;
  windowItem(key: string): string | null;
  deviceStorage(): { getItem(key: string): string | null; setItem(key: string, value: string): void; removeItem(key: string): void };
  fromProvider(provider: ProviderDescription | null, capabilities: unknown): void;
  saveCacheChannels(): void;
  learnProviderAccounts(providers: ProviderDescription[]): void;
  boxes(): ChannelBoxes;
  /**
   * The bar's picker was rebuilt (`#3417 docs-channel-filter`, `#3418
   * hide-channel`). The drawing below already shows the current subject,
   * so Documents only has to notice a scope that fell back because its
   * channel left the server's list, and redraw the list under All.
   */
  pickerFilled?(): void;
  /**
   * The Documents scope, where Documents is the view on screen, and null
   * anywhere else. The current view owns the picker's subject, while this
   * directory owns the channel facts and every option drawn for it. That
   * split keeps a Hidden level from looking like a vanished scope, and it
   * keeps a view switch from leaving the other view's standing option
   * behind. Unwired, the picker always shows the channel being read.
   */
  documentsPicker?(): { scope: string | null } | null;
  /** The picker's All channels value over Documents (`ALL_CHANNELS`). */
  allChannels?: string;
  /** Run `act` once the current task is done (`setTimeout(act, 0)`). */
  afterThisTask(act: () => void): void;
}

/** A channel as anything the server calls one may be handed to `channelName`. */
interface NamedLike { alias?: unknown; label?: unknown; id?: unknown }

/** Channel names, groups, the picker and the remembered channel. */
export interface ChannelDirectoryView {
  NO_CHANNEL_TO_READ: string;
  UNDESCRIBED_SERVICE: string;
  channelName(channel: unknown): string;
  chatServiceName(): string;
  learnProviders(providers: unknown): void;
  providerOfChannel(id: unknown): ProviderDescription | null;
  serviceLabel(key: string): string;
  channelGroups(channels?: ChannelInfo[]): { provider: string | null; heading: string; channels: ChannelInfo[] }[];
  channelsGrouped(): boolean;
  channelsInPickerOrder(): ChannelInfo[];
  applyChannelProvider(): void;
  pickerName(name: string): string;
  knownChannel(id: unknown): ChannelInfo | null;
  storedActiveChannel(): string;
  rememberActiveChannel(chosen?: boolean): void;
  fillChannelSelect(id: string): void;
  /**
   * `#3418 hide-channel`. Take the picker's own submenu entry, where
   * `value` is one: the picker redraws at the other level and opens
   * again, and no channel was chosen. False for a channel.
   */
  choosePickerLevel(value: string): boolean;
  /** `#3418`. Back to the level the current subject is on, as the picker is left. */
  resetPickerLevel(force?: boolean): void;
  /**
   * Redraw the picker for the current subject, at that subject's level
   * (`#3417`, `#3418`). A view switch, Documents being shown and a scope
   * choice all land here, because the options that were up may not even
   * name the new subject.
   */
  settleChannelPicker(): void;
  /** `#3418`. A key the picker itself heard, which means its list was closed. */
  notePickerKey(key: string): void;
  /** `#3418`. A pointer anywhere on the page: whatever key or dismissal grace stood is spent. */
  notePickerPointer(): void;
  adoptChannelList(payload: { channels?: ChannelInfo[]; hidden_channels?: ChannelInfo[] } | null | undefined): void;
}

/** The channel directory's drawing over `deps`. */
export function createChannelDirectoryView(deps: ChannelDirectoryViewDependencies): ChannelDirectoryView {
  // --- what to call a channel ----------------------------------------------------------------------
  //
  // `#39 channel-alias`. A name of the OWNER's own for a channel, because saying which channel he
  // means has to be possible out loud: `1532416065114607829` is unsayable, and a configured label
  // like "build noise" is not what anyone says either.
  //
  // THREE things this deliberately is not, each of them said on the screen as well as here:
  //
  //   * It is NOT a rename in Discord. The server keeps the name and never tells Discord; the
  //     channel keeps whatever it is called there. The server states that on every answer and this
  //     page shows THAT sentence rather than writing its own — same rule `#50 todo-view` follows
  //     with `read_state_notice`, and for the same reason: a second copy of a policy is a second
  //     thing that can go stale.
  //   * It is NOT visible to anyone outside this deployment.
  //   * It is NOT the agent's to choose. The agent is HANDED it — `list_channels` and the digest
  //     header carry it — and the server offers no tool that sets one. This editor is the only way
  //     in, and it is behind the write token, which is the operator's.
  //
  // ONE RULE, IN ONE PLACE: the alias when there is one, the configured label otherwise. Every
  // render of a channel's name on this page goes through `channelName`, so the picker, the head of
  // the channel and the head of the to-do list cannot come to disagree about what it is called.

  /**
   * The name to show for a channel, from anything the server calls a channel.
   *
   * Trimmed and emptiness-checked rather than a bare `alias || label`: the server refuses a blank
   * one, so an empty string arriving here means something upstream is wrong, and a picker with a
   * blank entry in it is worse than one showing the configured label.
   */
  function channelName(incoming: unknown): string {
    const channel = incoming as NamedLike | null | undefined;
    if (!channel) {
      return "this channel";
    }
    const alias = typeof channel.alias === "string" ? channel.alias.trim() : "";
    return alias || String(channel.label || channel.id || "this channel");
  }


  const NO_CHANNEL_TO_READ =
    "no channel to read — your channel list is empty. " +
    "Add one, or put a removed one back, in Settings.";

  /**
   * The one chat service as a noun phrase: its configured name, or a generic one.
   * `#3471 provider-name-from-backend`: with several described services there is no one
   * service to fall back to — the deployment-wide name lists them all ("Discord and
   * Slack"), and a channel whose provider isn't described belongs to none the page can
   * name — so the generic words stand, and each described channel names its own.
   */
  function chatServiceName(): string {
    if (deps.directory().providers().size > 1) return "the chat service";
    return deps.directory().providerName() || "the chat service";
  }

  /** Remember every provider's description, and the accounts each one speaks as. */
  function learnProviders(providers: unknown): void {
    deps.learnProviderAccounts(deps.directory().learnProviders(providers));
  }

  /** The provider description for the channel `id`, or null when the server did not say. */
  function providerOfChannel(id: unknown): ProviderDescription | null {
    return deps.directory().providerOf(id);
  }

  // --- channels grouped by service -----------------------------------------------------------------
  //
  // `#355 provider-grouped-channels`. One server may read several chat services, and a flat list of
  // their channels hides which is which: two called "general" are one name. So a channel picker
  // groups its channels under a header per service, in the order the server configures them, once
  // two or more services have channels. With one, or with a server that describes no services, the
  // list is exactly the flat one it always was. The closed picker shows the channel's name alone;
  // the open list carries the headers, so the bar keeps its width on a phone.

  /** The header a group shows: the service's name, with its key where two services share it. */
  function serviceLabel(key: string): string {
    const described = deps.directory().providers().get(key);
    const name = described && typeof described.name === "string" && described.name.trim()
      ? described.name.trim()
      : String(key);
    const shared = [...deps.directory().providers().values()].filter(
      (other) => other !== described && typeof other.name === "string" && other.name.trim() === name
    ).length > 0;
    return shared ? `${name} (${key})` : name;
  }

  /** The header of the group of channels whose service this server no longer describes. */
  const UNDESCRIBED_SERVICE = "Not connected";

  /**
   * `channels` by service: one group per described service that has channels, in the server's
   * order, then the channels of no described service (an added channel whose bridge is no longer
   * configured), never dropped.
   *
   * @returns {{provider: string | null, heading: string, channels: any[]}[]}
   */
  function channelGroups(channels: ChannelInfo[] = deps.directory().channels()): { provider: string | null; heading: string; channels: ChannelInfo[] }[] {
    const groups: { provider: string | null; heading: string; channels: ChannelInfo[] }[] = [...deps.directory().providers().keys()].map((key) => ({
      provider: /** @type {string | null} */ (key),
      heading: serviceLabel(key),
      channels: alphabetical(channels.filter((channel) => channel.provider === key)),
    }));
    const rest = channels.filter(
      (channel) => typeof channel.provider !== "string" || !deps.directory().providers().has(channel.provider)
    );
    groups.push({ provider: null, heading: UNDESCRIBED_SERVICE, channels: alphabetical(rest) });
    return groups.filter((group) => group.channels.length > 0);
  }

  /** Whether the pickers show service groups: two or more services have channels. */
  function channelsGrouped(): boolean {
    return channelGroups().length >= 2;
  }

  // --- channels hidden from the picker -------------------------------------------------------------
  //
  // `#3418 hide-channel`. The owner: "if I simply hide it, it will stop polluting my channel
  // picker in the app but will still be available to search. In order to find the previously
  // hidden channels, I suggest that if there are a non-zero number of hidden channels that we
  // [have a] hidden option in the channel picker and if you pick that it goes into a sub menu
  // to actually pick which hidden channel".
  //
  // The picker is a native <select>, and it stays one: a custom menu would give up the phone's
  // own picker, type-ahead and the keys. A native select has no submenu, though — an <optgroup>
  // is only a heading, with every hidden channel still in the list it was hidden from. So the
  // select carries one level at a time. The main level lists the channels that aren't hidden,
  // and, only while some are, a last entry "Hidden (n) ›". Choosing that entry chooses no
  // channel: the select redraws with "‹ Channels" and the hidden ones, and opens again. Where
  // the platform won't reopen it from code, it stands at that level for the next tap, and
  // leaving the picker puts it back on the level its current subject is on.
  //
  // The current subject is never lost in either level. Where it isn't in the level drawn,
  // it rides as a hidden option of its own, which the closed picker shows and the open list
  // doesn't, so the bar always names the channel being read, or the Documents scope where
  // that view stands. Choosing a channel any other way — a search hit, a link, Back — moves
  // the picker to that channel's level, through the selection's own subscription below.

  /** The picker's submenu entries: no id a chat service gives a channel starts with "*". */
  const HIDDEN_LEVEL = "*hidden";
  const CHANNELS_LEVEL = "*channels";

  /** Which level the bar's picker is drawn at. */
  let pickerLevel: "channels" | "hidden" = "channels";
  /** While the picker is being drawn, its own choice of the showing channel moves no level. */
  let drawingPicker = false;
  /**
   * Whether a key that moves a closed select just reached the picker, in this task only.
   * An open native list swallows its keys, so a keydown the page hears proves the list was
   * closed at that instant, where arrows and type-ahead step the value and fire change from
   * that key's own default, inside its task. The submenu entries don't act on that change:
   * a closed ArrowDown onto Hidden would otherwise pop the submenu open, and one from the
   * standing option in a dismissed submenu would flip straight back before the reader
   * reached any hidden channel (probed in Chromium 149). The guard expires with the task,
   * because it doesn't prove a later change came from a closed list — Space and, on a Mac,
   * the arrows open a focused picker rather than stepping it, and Ctrl/Cmd+K with the picker
   * already focused lets the select hear "k" before `pickChannel()` opens the list, so a
   * standing flag would refuse the Hidden entry the reader then picks from the open list.
   */
  let closedKey = false;
  /** Which key the closed-key guard and its expiry belong to; a newer key supersedes both. */
  let closedKeyToken = 0;
  /**
   * Whether a level choice is still waiting for its dismissal to settle. Dismissing a native
   * picker may blur the select on some phones, and a blur that reset the level at once would
   * make the submenu unreachable where showPicker() is refused, so the blur that arrives with
   * the dismissal settles nothing. The grace is bounded to that dismissal, though, since
   * where dismissal doesn't blur — Escape or a click outside an open desktop list, with focus
   * staying on the select — the reader's real departure is the next blur there is. It ends
   * when the picker reopened (a task later, so a blur already on its way still counts as the
   * dismissal's), and any key the picker hears or pointer anywhere on the page spends it,
   * because a departure the reader makes is always one of those first: Tab is a keydown on
   * the select, and a click elsewhere is a pointerdown before focus moves.
   */
  let levelJustChosen = false;
  /** Which level choice the grace belongs to; a newer choice supersedes its expiry. */
  let levelChoiceToken = 0;

  /** The server's channels split by the owner's hide choices, each in the server's order. */
  function pickerSplit(): { visible: ChannelInfo[]; hidden: ChannelInfo[] } {
    const ids = deps.pickerHidden.ids();
    const visible: ChannelInfo[] = [];
    const hidden: ChannelInfo[] = [];
    for (const channel of deps.directory().channels()) {
      (ids.has(String(channel.id)) ? hidden : visible).push(channel);
    }
    return { visible, hidden };
  }

  /** The level channel `id` is on, or the main one for no channel. */
  function levelOf(id: string): "channels" | "hidden" {
    return id && deps.pickerHidden.hidden(id) && deps.directory().known(id) ? "hidden" : "channels";
  }

  /**
   * What the picker is about right now: the Documents scope where that
   * view stands, with null for All, and null itself anywhere else, where
   * the channel being read is the subject (`#3417`, `#3418`).
   */
  function documentsSubject(): { scope: string | null } | null {
    try {
      return deps.documentsPicker?.() ?? null;
    } catch {
      return null;
    }
  }

  /** The level the current subject stands on: All is the main level's head. */
  function subjectLevel(): "channels" | "hidden" {
    const documents = documentsSubject();
    return levelOf(documents ? (documents.scope ?? "") : deps.selectedChannelId());
  }

  // The channel view's own title for the picker, taken before Documents
  // first borrows the control, so giving it back needs no second copy.
  let channelTitle: string | null = null;

  /**
   * The channels in the order the bar's picker shows them: grouped by service when it is, else the
   * server's own order. Alt+↑ and Alt+↓ step through this order, and a picker with nothing to keep
   * opens on its first.
   */
  function alphabetical(channels: ChannelInfo[]): ChannelInfo[] {
    return channelsAlphabetical(channels, (channel) => pickerName(channelName(channel)));
  }

  function orderOf(channels: ChannelInfo[]): ChannelInfo[] {
    return channelGroups(channels).length >= 2
      ? channelGroups(channels).flatMap((group) => group.channels)
      : alphabetical(channels);
  }

  /**
   * The channels Alt+↑ and Alt+↓ step through: the main level's, in its order (`#3418`).
   * A hidden channel is out of the picker, so stepping doesn't walk into one either;
   * `stepChannel` leaves a hidden channel being read for the nearest end of this list.
   */
  function channelsInPickerOrder(): ChannelInfo[] {
    return orderOf(pickerSplit().visible);
  }


  /**
   * Act on the selected channel's own provider: its threads, its read cursor, its live delivery.
   *
   * Called before anything reads the new channel, because whether to read a timeline or a flat
   * history is exactly the kind of decision that must not be made with another service's answer.
   */
  function applyChannelProvider(): void {
    const provider = providerOfChannel(deps.selectedChannelId());
    deps.fromProvider(provider, deps.directory().capabilities());
    deps.renderLiveState();
  }

  // `sentenceStart` is web/src/foundation's (`#624 voice-page-modularity`).


  /**
   * A channel's name in a picker: its name without a leading '#'. `#371 channel-search-hash`.
   *
   * A native <select> finds an option by the first letters of its text as they are typed, so a Slack
   * channel listed as `#team-builds` was never reached by typing `team`. The '#' says only that it is
   * a Slack channel, which the picker's service header (or Settings' Service row) says already.
   * Everywhere else a channel keeps its name as written.
   */
  function pickerName(name: string): string {
    return name.replace(/^#+\s*/, "") || name;
  }

  function knownChannel(id: unknown): ChannelInfo | null {
    return deps.directory().known(id);
  }

  /**
   * The channel to open on: the one this window was on, which a reload of it comes back to, and for a
   * brand-new window, which has none, the one chosen last in any window. `#265 window-channel-memory`.
   * One the server no longer lists gives way to its first, in `fillChannelSelect`, as it always has.
   */
  function storedActiveChannel(): string {
    const own = deps.windowItem(deps.activeChannelKey);
    if (own) return own;
    try {
      return deps.deviceStorage().getItem(deps.activeChannelKey) || "";
    } catch (_error) {
      return "";
    }
  }

  /**
   * Keep the channel on the bar as this window's. `chosen`, when the reader changed to it: then it is
   * also the device's, the one a brand-new window opens on. A channel only put on the bar — the one a
   * new window opened on, a list redrawn — is this window's alone, so another window's choice is not
   * taken back by a window that merely reloaded. `#265 window-channel-memory`.
   */
  function rememberActiveChannel(chosen = false): void {
    const id = deps.selectedChannelId();
    deps.keepWindowItem(deps.activeChannelKey, id || null);
    if (!chosen) return;
    try {
      if (id) deps.deviceStorage().setItem(deps.activeChannelKey, id);
      else deps.deviceStorage().removeItem(deps.activeChannelKey);
    } catch (_error) {
      // Switching spaces still works when this browser cannot retain the preference.
    }
  }

  /**
   * Redraw one channel picker from the directory's channels (`channelDirectory`), keeping the bar's
   * on its current subject and at the level the reader is browsing.
   *
   * A rename is a redraw, NOT a change of channel. Rebuilding the options moves a `select` to its
   * first entry unless the value is put back, and doing that to `#discord-channel` would silently
   * move the Discord view to a different channel because a name changed somewhere else. The reading
   * selection is maintained on every redraw, Documents included, because a channel removed behind
   * that view still has to give way before the reader returns to it. Only the drawn subject follows
   * the view: All and the scope over Documents, and the channel being read anywhere else.
   */
  function fillChannelSelect(id: string): void {
    if (id === "settings-channel") return deps.boxes().fillSettingsSelect();
    // Nothing has landed yet, so the empty list proves nothing and this redraw settles
    // nothing (`#3417`, `#3418`, `#265 window-channel-memory`). The boot shows a view
    // before the saved shell or client-config adopts a list, and a view switch redraws
    // the picker outright; drawing then found no channel to show, and remembering that
    // erased this window's own channel, so the list arriving a moment later opened the
    // reload on whichever channel another window had chosen last. A synced hide or a
    // Documents entry that early has no more business forgetting it. An adopted empty
    // list is a different answer and still draws below, selection and all, because the
    // server really lists none then; whoever adopts the first list fills this picker.
    if (deps.directory().channelIds() === null) return;
    const select = deps.el(id) as HTMLSelectElement;
    // Restore only an ID still present in the server's current channel list. Settings has its own
    // picker and must not change the remembered reading destination merely by editing a channel.
    // The bar's picker shows the selection (`navigation`), so its channel is the selection's.
    const chosen = deps.selectedChannelId() || storedActiveChannel();
    const { visible, hidden } = pickerSplit();
    const documents = documentsSubject();
    // Which channel a fresh window opens on is still the server's first, as it always was,
    // except that a hidden one isn't where a fresh window starts (`#3418`): the first channel
    // still in the picker, and a hidden one only where they're all hidden. A channel this
    // window or device remembers is kept even where it's hidden, because that's where the
    // reader left off.
    const groupedVisible = channelGroups(visible).length >= 2;
    const opening = visible.length > 0 ? (groupedVisible ? orderOf(visible) : visible) : hidden;
    const all = deps.directory().channels();
    const showing = all.some((channel) => String(channel.id) === String(chosen))
        ? chosen
        : opening.length > 0
          ? opening[0]!.id
          : "";
    // Opening on a remembered hidden subject opens at its level, rather than at a main
    // level that doesn't list it. Only where nothing was chosen yet: a redraw while the
    // reader browses the other level — looking through Hidden, say, when another device
    // hides something — keeps that level and changes no scope.
    if (!deps.selectedChannelId() && showing) {
      pickerLevel = levelOf(documents ? (documents.scope ?? "") : String(showing));
    }
    // A level with nothing in it isn't a level: no hidden channels means no submenu, and
    // every channel hidden means the submenu is the only list there is. All still stands
    // at its head over Documents, so that list is never a dead end either.
    if (pickerLevel === "hidden" && hidden.length === 0) pickerLevel = "channels";
    if (pickerLevel === "channels" && visible.length === 0 && hidden.length > 0) pickerLevel = "hidden";
    const drawn = pickerLevel === "hidden" ? hidden : visible;
    select.replaceChildren();
    const optionFor = (channel: ChannelInfo): HTMLOptionElement => {
      const option = document.createElement("option");
      option.value = channel.id as unknown as string;
      option.textContent = pickerName(channelName(channel));
      return option;
    };
    const entryFor = (value: string, words: string): HTMLOptionElement => {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = words;
      return option;
    };
    const readingTitle = channelTitle ?? (channelTitle = String(select.title ?? ""));
    // All first at either level (`#3417`): the global list includes hidden channels,
    // because hiding is about the picker alone, and a reader browsing the submenu
    // shouldn't have to climb out of it just to widen the list again. The word stays
    // short, since the phone's selector is under 90px and the control's own name and
    // the channel names under it say the rest.
    const allChannels = deps.allChannels ?? "*";
    if (documents) select.append(entryFor(allChannels, "All"));
    // The subject, where this level doesn't list it: a hidden option, which the closed
    // picker shows and the open list leaves out. Over Documents that's the scoped
    // channel, never the one being read behind it, so browsing Hidden can't strand
    // or quietly widen a visible scope nobody hid.
    const subject = documents ? documents.scope : String(showing);
    const current = subject
      ? all.find((channel) => String(channel.id) === String(subject))
      : undefined;
    if (current && !drawn.some((channel) => String(channel.id) === String(subject))) {
      const standing = optionFor(current);
      standing.hidden = true;
      select.append(standing);
    }
    if (pickerLevel === "hidden" && visible.length > 0) {
      select.append(entryFor(CHANNELS_LEVEL, "‹ Channels"));
    }
    // `#355 provider-grouped-channels`. Each level groups its channels by service once two or
    // more have channels there; each group is an <optgroup>, so the open list has a header
    // per service, and two hidden channels called "general" still say which is which.
    if (channelGroups(drawn).length >= 2) {
      for (const group of channelGroups(drawn)) {
        const header = document.createElement("optgroup");
        // The attribute, not the property of that name: reading or writing a `label` property is
        // what the server's `#39 channel-alias` guard counts, as a channel named past its alias.
        header.setAttribute("label", group.heading);
        header.append(...group.channels.map(optionFor));
        select.append(header);
      }
    } else {
      for (const channel of orderOf(drawn)) select.append(optionFor(channel));
    }
    if (pickerLevel === "channels" && hidden.length > 0) {
      select.append(entryFor(HIDDEN_LEVEL, `Hidden (${hidden.length}) ›`));
    }
    // The words follow the subject, and stay put at either level: the closed value is
    // often a channel from the other one, while the entries say where they go.
    select.title = documents
      ? "Which channel's documents to show, or all channels."
      : readingTitle;
    select.setAttribute("aria-label", documents ? "documents channel" : "channel");
    // The selection is kept on its channel or moved to the first, through its owner.
    // That owner's projection writes the reading channel into the select, so the
    // subject's value goes back afterwards, in the same task as the redraw.
    drawingPicker = true;
    try {
      deps.selectionOwner().selectChannel(String(showing));
    } finally {
      drawingPicker = false;
    }
    select.value = documents ? (documents.scope ?? allChannels) : String(showing);
    rememberActiveChannel();
    deps.pickerFilled?.();
  }

  /** `#3418`. The picker's submenu entry chooses no channel; it changes the level. */
  function choosePickerLevel(value: string): boolean {
    const closed = closedKey;
    closedKey = false;
    closedKeyToken += 1;
    if (value !== HIDDEN_LEVEL && value !== CHANNELS_LEVEL) return false;
    if (closed) {
      // Arrows or type-ahead on the closed picker: the list stops where it stood, as it
      // does at either end, rather than a menu popping open under a keystroke.
      fillChannelSelect("discord-channel");
      return true;
    }
    pickerLevel = value === HIDDEN_LEVEL ? "hidden" : "channels";
    levelJustChosen = true;
    const choice = ++levelChoiceToken;
    fillChannelSelect("discord-channel");
    // Open the level just drawn. The choice that asked for it was the reader's own gesture,
    // so the platforms that gate showPicker() on one allow this; where one still refuses,
    // the picker stands at the new level and the next tap opens it there. A frame later,
    // because the list the reader chose from is still closing in this one.
    const select = deps.el("discord-channel") as HTMLSelectElement & { showPicker?: () => void };
    if (typeof select.focus === "function") select.focus();
    const open = () => {
      try {
        // Only where the picker still holds the reader: a frame that opens a menu after
        // focus moved on would take the screen from whatever they moved to. Focus elsewhere
        // also means the reader has left, whatever blur the dismissal spared, so the level
        // settles here rather than standing in the submenu.
        const active = typeof document === "object" ? document.activeElement : null;
        if (active && active !== select && active !== document.body) {
          if (choice === levelChoiceToken) resetPickerLevel(true);
          return;
        }
        if (typeof select.showPicker !== "function") return;
        select.showPicker();
        // The new level is open, so the dismissal this grace exists for is over. It ends a
        // task later rather than at once, because that dismissal's blur may already be on
        // its way, and it mustn't reset the level under the open list.
        deps.afterThisTask(() => {
          if (choice === levelChoiceToken) levelJustChosen = false;
        });
      } catch (_error) {
        // Refused: the level stands for the next tap, and the grace stands with it until
        // the dismissal's blur or the reader's next key or pointer spends it.
      }
    };
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(open);
    else open();
    return true;
  }

  /**
   * `#3418`. Leaving the picker puts it back on the current subject's level. A blur
   * keyed to the channel being read would strand Documents in the wrong half of the
   * picker whenever its scope differs, which is the ordinary case here.
   */
  function resetPickerLevel(force = false): void {
    closedKey = false;
    closedKeyToken += 1;
    if (levelJustChosen && !force) {
      levelJustChosen = false;
      return;
    }
    levelJustChosen = false;
    const wanted = subjectLevel();
    if (wanted === pickerLevel) return;
    pickerLevel = wanted;
    fillChannelSelect("discord-channel");
  }

  /**
   * The picker redrawn for whoever it's about now (`#3417`, `#3418`). Unlike leaving
   * it, this always redraws: the old view's options may carry its standing channel
   * and All, and may not name the new subject at all. A pending dismissal grace or
   * closed key belonged to the old subject, so neither survives the switch.
   */
  function settleChannelPicker(): void {
    closedKey = false;
    closedKeyToken += 1;
    levelJustChosen = false;
    levelChoiceToken += 1;
    pickerLevel = subjectLevel();
    fillChannelSelect("discord-channel");
  }

  /**
   * `#3418`. A key the picker heard: its list was closed, where the key moves the value, and
   * the change that key's own default fires is the only one the guard covers. The key is also
   * the reader acting again after a level choice, so it spends the dismissal grace: Tab away
   * from a submenu Escape dismissed without a blur settles the level on the blur that follows.
   */
  function notePickerKey(key: string): void {
    levelJustChosen = false;
    closedKey = ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End",
      "PageDown", "PageUp"].includes(key) || key.length === 1;
    const token = ++closedKeyToken;
    if (!closedKey) return;
    deps.afterThisTask(() => {
      if (token === closedKeyToken) closedKey = false;
    });
  }

  /**
   * `#3418`. A pointer anywhere on the page, before focus moves: a tap on the picker itself,
   * or the click elsewhere that takes focus away from it. Either way the reader is acting
   * again, so neither a closed key nor a dismissal grace from before it still stands.
   */
  function notePickerPointer(): void {
    closedKey = false;
    closedKeyToken += 1;
    levelJustChosen = false;
  }

  // A channel chosen any other way — a search hit in a hidden channel, a link, Back —
  // moves the picker to that channel's level, so the bar can always name what's being
  // read. Behind Documents the reading selection isn't the subject, though, and its
  // own projection has just written that channel into the select: the picker is drawn
  // again at the level being browsed, which restores All or the scope without moving
  // either one.
  const owner = deps.selectionOwner();
  if (typeof owner.subscribe === "function") {
    owner.subscribe((snapshot) => {
      if (drawingPicker) return;
      if (documentsSubject()) {
        fillChannelSelect("discord-channel");
        return;
      }
      const wanted = levelOf(snapshot.channelId);
      if (wanted === pickerLevel) return;
      pickerLevel = wanted;
      fillChannelSelect("discord-channel");
    });
  }

  /** Take the server's whole answer about the list: both pickers, the hidden list, the cache. */
  function adoptChannelList(payload: { channels?: ChannelInfo[]; hidden_channels?: ChannelInfo[] } | null | undefined): void {
    if (payload && Array.isArray(payload.channels)) deps.directory().setChannels(payload.channels);
    if (payload && Array.isArray(payload.hidden_channels)) deps.directory().setHidden(payload.hidden_channels);
    deps.saveCacheChannels();
    deps.boxes().fillServiceSelect();
    fillChannelSelect("discord-channel");
    fillChannelSelect("settings-channel");
    deps.boxes().renderHiddenChannels();
  }


  return {
    NO_CHANNEL_TO_READ, UNDESCRIBED_SERVICE, channelName, chatServiceName, learnProviders,
    providerOfChannel, serviceLabel, channelGroups, channelsGrouped, channelsInPickerOrder,
    applyChannelProvider, pickerName, knownChannel, storedActiveChannel, rememberActiveChannel,
    fillChannelSelect, choosePickerLevel, resetPickerLevel, settleChannelPicker, notePickerKey, notePickerPointer, adoptChannelList,
  };
}
