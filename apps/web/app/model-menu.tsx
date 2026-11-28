import { Building2, Check, ChevronLeft, ChevronRight, ChevronUp, Pin } from "lucide-react";
import { useEffect, useId, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import type { Effort } from "./bindings/Effort";
import type { HarnessKind } from "./bindings/HarnessKind";
import type { ModelPin } from "./bindings/ModelPin";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { ProviderModel } from "./bindings/ProviderModel";
import {
  EFFORT_LABELS,
  MACHINE_PROVIDER,
  chipName,
  levelChoices,
  levelLabel,
  machineLabel,
  modelSource,
  moreRows,
  pickConfig,
  pickOnMachine,
  pinnedList,
  samePin,
  togglePin,
  type ModelMachine,
  type Pick,
} from "./model-picker";
import { cuttable } from "./format";
import { HARNESS_LABELS, harnessOf } from "./harnesses";
import { pickable } from "./model-visibility";
import { providerReady, useCatalogs, usePage, type ChatView } from "./shell-state";
import { ICON_SIZE } from "./icons";

/**
 * Room the list and a side menu need side by side, right of the button, in pixels: .menu-panel's
 * widest 26rem and .menu-panel.more's 23rem at the 15px root size, the gap and a margin
 * (app.css). With less, a side menu takes the list's place.
 */
const SIDE_BY_SIDE_PX = 760;
/** How long a side menu opened by hovering stays while the mouse is on another row: it may be crossing to it. */
const CLOSE_DELAY_MS = 300;

type Side = "thinking" | "more";

/**
 * Why a provider can't be used: the chat's team has no key for it. The team's managers get a link
 * to Settings → Providers (`onAdd` runs first, to close what the note sits in); a member is told
 * who adds them.
 */
export function NoKeyNote({ view, className, onAdd }: { view: ChatView; className: string; onAdd?: () => void }) {
  const { teams } = useCatalogs();
  const { setSettings } = usePage();
  const manages = (teams.status === "ready" ? teams.data : []).find((t) => t.id === view.teamId)?.manages ?? true;
  return manages ? (
    <p className={className}>
      No key:{" "}
      <button
        type="button"
        className="link"
        title="Settings → Providers"
        onClick={() => {
          onAdd?.();
          setSettings("providers");
        }}
      >
        add one
      </button>
    </p>
  ) : (
    <p className={className} title="The team's organization owners and admins add its keys">
      No key: ask an owner or admin
    </p>
  );
}

/**
 * The bottom bar's model dropdown: the team whose keys pay (when there is a choice), the pinned
 * models (and the chat's own, always), the chat's thinking level in a side menu, and every
 * provider's models under More models, where they are pinned and unpinned, then the models each
 * online machine the chat may use offers: the account's, then those shared with its team, headed
 * with their owner (not pinned, in this version). Plain buttons rather
 * than ARIA menu roles, since a More models row holds a pin button; a row that opens a side menu
 * says so with `aria-expanded`.
 */
/** The chat's model: a harness's, from its machine (`HarnessMenu`), or any provider's. */
export function ModelMenu({ view }: { view: ChatView }) {
  const harness = harnessOf(view.provider);
  return harness === undefined ? <ProviderMenu view={view} /> : <HarnessMenu view={view} kind={harness} />;
}

/**
 * A harness worker's model and effort: what its CLI offers on its machine, as the machine last
 * reported. It stays on its CLI and its machine.
 */
function HarnessMenu({ view, kind }: { view: ChatView; kind: HarnessKind }) {
  const { models, machines } = useCatalogs();
  const listed = models.status === "ready" ? models.data.models : [];
  const current = listed.find((model) => model.id === view.model);
  const machine =
    machines.status === "ready" ? machines.data.machines.find((m) => m.id === view.machineId)?.name : undefined;
  return (
    <div className="row">
      <span className="tag">{HARNESS_LABELS[kind]}</span>
      <select
        aria-label="Model"
        value={view.model ?? ""}
        onChange={(event) => view.setConfig({ model: event.target.value })}
      >
        {current === undefined && view.model !== null && <option value={view.model}>{view.model}</option>}
        {listed.map((model) => (
          <option key={model.id} value={model.id}>
            {model.name}
          </option>
        ))}
      </select>
      {current !== undefined && current.efforts.length > 0 && (
        <select
          aria-label="Effort"
          value={view.effort ?? ""}
          onChange={(event) =>
            view.setConfig({ effort: event.target.value === "" ? null : (event.target.value as Effort) })
          }
        >
          <option value="">Default</option>
          {current.efforts.map((effort) => (
            <option key={effort} value={effort}>
              {effort}
            </option>
          ))}
        </select>
      )}
      {machine !== undefined && <span className="muted small">on {machine}</span>}
    </div>
  );
}

function ProviderMenu({ view }: { view: ChatView }) {
  const { providers, modelLists, pins, visibility, teams, modelMachines, reloadModelMachines } = useCatalogs();
  const teamChoices = teams.status === "ready" ? teams.data : [];
  // A chat whose team its account may no longer use shows it, so it can move.
  const teamGone = view.teamId !== null && teams.status === "ready" && !teamChoices.some((t) => t.id === view.teamId);
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [side, setSide] = useState<Side | null>(null);
  const [stacked, setStacked] = useState(false);
  /** The space above the button and right of its left edge, in pixels: no panel is larger. */
  const [room, setRoom] = useState({ above: 0, right: 0 });
  const [query, setQuery] = useState("");
  const closeTimer = useRef<number | undefined>(undefined);
  /** Where focus goes once the menu has rendered: the first of these selectors that matches. */
  const focusNext = useRef<string[]>([]);
  const { wantAll } = modelLists;

  useEffect(() => {
    const element = menu.current;
    if (element === null) return;
    // It opens in the top layer, so it is placed above its button then, as the copy menu is.
    const place = (event: Event) => {
      if ((event as ToggleEvent).newState !== "open" || button.current === null) return;
      const box = button.current.getBoundingClientRect();
      element.style.left = `${box.left}px`;
      element.style.bottom = `${window.innerHeight - box.top + 4}px`;
      setRoom({ above: box.top - 12, right: window.innerWidth - box.left - 8 });
      setStacked(window.innerWidth - box.left < SIDE_BY_SIDE_PX);
    };
    const toggled = (event: Event) => {
      const opened = (event as ToggleEvent).newState === "open";
      window.clearTimeout(closeTimer.current);
      setOpen(opened);
      if (opened) {
        wantAll();
        // Which machines are online and offer models now, and which are shared with the team.
        reloadModelMachines();
        focusNext.current = ["[data-panel='main'] [aria-current='true']", "[data-panel='main'] [data-row]"];
      } else {
        setSide(null);
        setQuery("");
      }
    };
    element.addEventListener("beforetoggle", place);
    element.addEventListener("toggle", toggled);
    return () => {
      element.removeEventListener("beforetoggle", place);
      element.removeEventListener("toggle", toggled);
      window.clearTimeout(closeTimer.current);
    };
  }, [wantAll, reloadModelMachines]);

  useEffect(() => {
    const root = menu.current;
    if (root === null || focusNext.current.length === 0) return;
    for (const selector of focusNext.current) {
      const target = root.querySelector<HTMLElement>(selector);
      if (target !== null) {
        target.focus();
        break;
      }
    }
    focusNext.current = [];
  });

  const known = providers.status === "ready" ? providers.data : [];
  const labelOf = (provider: string) => known.find((p) => p.id === provider)?.label ?? provider;
  /** `model` in the list of `source` (`modelSource`): a provider's, or a machine's. */
  const find = (source: string | null, model: string): ProviderModel | undefined => {
    const list = source === null ? null : modelLists.get(source);
    return list?.status === "ready" ? list.data.models.find((m) => m.id === model) : undefined;
  };
  const linked = modelMachines.status === "ready" ? modelMachines.data : [];
  const onMachine = view.provider === MACHINE_PROVIDER;
  /**
   * The machine the chat's model runs on; undefined for a provider's model, or once it was removed
   * or is no longer shared with the chat's team.
   */
  const modelMachine = onMachine ? linked.find((m) => m.id === view.modelMachineId) : undefined;
  const current: ModelPin | null =
    view.provider !== null && view.model !== null ? { provider: view.provider, model: view.model } : null;
  const currentSource = view.provider === null ? null : modelSource(view.provider, view.modelMachineId);
  const currentModel = current === null ? undefined : find(currentSource, current.model);
  const level = levelLabel(currentModel, view.effort);
  const name = currentModel?.name ?? view.model ?? "Model";
  const chip = chipName(view.provider, name);
  const pinned = pins.pins.status === "ready" ? pins.pins.data : [];
  const rules = visibility.rules.status === "ready" ? visibility.rules.data : [];

  const close = () => menu.current?.hidePopover();
  const choose = (picked: Pick) => {
    view.setConfig(picked);
    close();
  };
  const pick = (provider: string, model: ProviderModel) => choose(pickConfig(provider, model, view.effort));
  const setLevel = (effort: Effort | null) => {
    view.setConfig({ effort });
    close();
  };
  const openSide = (which: Side, focus: boolean) => {
    window.clearTimeout(closeTimer.current);
    setSide(which);
    if (focus) focusNext.current = [`[data-panel='${which}'] [data-row]`];
  };
  const closeSide = () => {
    if (side === null) return;
    focusNext.current = [`[data-opens='${side}']`];
    setSide(null);
  };
  // With a mouse, hovering a "›" row opens its side menu, and hovering another row closes it after
  // a moment. Not where the side menu takes the list's place: it would swap under the pointer.
  const hover = (which: Side | null) => (event: PointerEvent) => {
    if (event.pointerType !== "mouse" || stacked) return;
    window.clearTimeout(closeTimer.current);
    if (which !== null) setSide(which);
    else if (side !== null) closeTimer.current = window.setTimeout(() => setSide(null), CLOSE_DELAY_MS);
  };
  const keepSide = () => window.clearTimeout(closeTimer.current);

  // Up and Down move through the open panel, Right opens a row's side menu, Left closes it. Escape
  // closes the whole menu (the popover's light dismiss).
  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const target = event.target as HTMLElement;
    // The team select's keys are its own: Up and Down pick a team there.
    if (target.closest("select") !== null) return;
    const panel = target.closest<HTMLElement>("[data-panel]");
    if (panel === null) return;
    const typing = target instanceof HTMLInputElement;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      const rows = [...panel.querySelectorAll<HTMLElement>("[data-row]")];
      // From a pin button, from its row.
      const from = target.closest("[data-item]")?.querySelector<HTMLElement>("[data-row]") ?? target;
      const at = rows.indexOf(from);
      const next = event.key === "ArrowDown" ? (rows[at + 1] ?? rows[0]) : (rows[at - 1] ?? rows.at(-1));
      next?.focus();
      event.preventDefault();
    } else if (event.key === "ArrowRight" && !typing) {
      const opens = target.dataset.opens;
      if (opens === "thinking" || opens === "more") {
        openSide(opens, true);
        event.preventDefault();
      }
    } else if (event.key === "ArrowLeft" && !typing && panel.dataset.panel !== "main") {
      closeSide();
      event.preventDefault();
    }
  }

  const cap = { maxHeight: `min(${room.above}px, 70dvh, 32rem)`, maxWidth: `min(${room.right}px, 26rem)` };
  const back = stacked && (
    <button type="button" className="menu-row" data-row onClick={closeSide}>
      <ChevronLeft size={ICON_SIZE.menu} aria-hidden="true" />
      <span className="row-name">Back</span>
    </button>
  );

  /** One provider's part of More models; nothing when a search leaves it empty. */
  const moreSection = (provider: ProviderInfo): ReactNode => {
    const ready = providerReady(provider);
    const list = modelLists.get(provider.id);
    const listed = ready && list.status === "ready" ? list.data.models : [];
    const shown = new Set(
      pickable(listed, provider.id, rules, provider.id === view.provider ? view.model : null).map((m) => m.id),
    );
    const rows = moreRows(provider.id, listed, shown, pinned, query);
    const searching = query.trim() !== "";
    let note: ReactNode = null;
    if (!ready) {
      note = searching ? null : <NoKeyNote view={view} className="menu-note muted small" onAdd={close} />;
    } else if (list.status === "loading") {
      note = <p className="menu-note muted small">Loading…</p>;
    } else if (list.status === "error") {
      note = (
        <p className="menu-note error">
          Couldn't load the models: {list.message}{" "}
          <button type="button" className="link" onClick={() => modelLists.reload(provider.id)}>
            Retry
          </button>
        </p>
      );
    } else if (rows.length === 0 && !searching) {
      note = <p className="menu-note muted small">No models.</p>;
    }
    if (note === null && rows.length === 0) return null;
    return (
      <section key={provider.id} aria-label={provider.label}>
        <h3 className="menu-heading">{provider.label}</h3>
        {note}
        {rows.map((row) => {
          const pin = { provider: provider.id, model: row.id };
          const isPinned = pinned.some((p) => samePin(p, pin));
          const isCurrent = current !== null && samePin(pin, current);
          return (
            <div key={row.id} className="more-row" data-item>
              <button
                type="button"
                className="menu-row"
                data-row
                aria-current={isCurrent ? "true" : undefined}
                aria-disabled={row.model === null ? "true" : undefined}
                title={row.id}
                onClick={() => row.model !== null && pick(provider.id, row.model)}
              >
                <span className="row-name">{row.name}</span>
                {row.model?.supports_tools === false && <span className="muted small">no tools</span>}
                {row.model === null && list.status === "ready" && <span className="muted small">not listed</span>}
                <Check className="tick" size={ICON_SIZE.menu} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="pin-toggle"
                aria-pressed={isPinned}
                aria-label={`Pin ${row.name}`}
                title={isPinned ? "Unpin" : "Pin"}
                disabled={pins.pins.status !== "ready"}
                onClick={() => pins.save(togglePin(pinned, pin))}
              >
                <Pin size={ICON_SIZE.inline} aria-hidden="true" fill={isPinned ? "currentColor" : "none"} />
              </button>
            </div>
          );
        })}
      </section>
    );
  };

  /** One machine's part of More models: the models its model server lists; nothing when a search leaves it empty. */
  const machineSection = (machine: ModelMachine): ReactNode => {
    const list = modelLists.get(`machine:${machine.id}`);
    const needle = query.trim().toLowerCase();
    const rows = (list.status === "ready" ? list.data.models : [])
      .filter((m) => needle === "" || m.name.toLowerCase().includes(needle) || m.id.toLowerCase().includes(needle))
      .sort((a, b) => a.name.localeCompare(b.name));
    let note: ReactNode = null;
    if (list.status === "loading") {
      note = <p className="menu-note muted small">Loading…</p>;
    } else if (list.status === "error") {
      note = (
        <p className="menu-note error">
          Couldn't load the models: {list.message}{" "}
          <button type="button" className="link" onClick={() => modelLists.reload(`machine:${machine.id}`)}>
            Retry
          </button>
        </p>
      );
    } else if (rows.length === 0 && needle === "") {
      note = <p className="menu-note muted small">No models.</p>;
    }
    if (note === null && rows.length === 0) return null;
    return (
      <section key={`machine:${machine.id}`} aria-label={`Models on ${machineLabel(machine)}`}>
        <h3 className="menu-heading">On {machineLabel(machine)}</h3>
        {note}
        {rows.map((model) => (
          <button
            key={model.id}
            type="button"
            className="menu-row"
            data-row
            aria-current={
              onMachine && view.modelMachineId === machine.id && view.model === model.id ? "true" : undefined
            }
            title={model.id}
            onClick={() => choose(pickOnMachine(machine.id, model, view.effort))}
          >
            <span className="row-name">{model.name}</span>
            <Check className="tick" size={ICON_SIZE.menu} aria-hidden="true" />
          </button>
        ))}
      </section>
    );
  };
  const offering = linked.filter((m) => m.online && m.offers_models);

  return (
    <>
      <button
        type="button"
        ref={button}
        className="model-button"
        popoverTarget={`${id}-menu`}
        aria-label={`Model: ${name}${modelMachine === undefined ? "" : ` on ${modelMachine.name}`}${level === null ? "" : `, thinking ${level}`}`}
        title={
          current === null
            ? undefined
            : onMachine
              ? `${modelMachine?.name ?? "A removed machine"}: ${current.model}`
              : `${labelOf(current.provider)}: ${current.model}`
        }
      >
        <span className="model-name" data-long={cuttable(chip) ? "" : undefined}>
          {chip}
        </span>
        {modelMachine !== undefined && <span className="muted">· {modelMachine.name}</span>}
        {level !== null && <span className="muted model-level">· {level}</span>}
        <ChevronUp size={ICON_SIZE.inline} aria-hidden="true" />
      </button>
      <div
        id={`${id}-menu`}
        popover="auto"
        ref={menu}
        className="model-menu"
        role="group"
        aria-label="Model"
        onKeyDown={onKeyDown}
      >
        {open && (
          <>
            <div className="menu-panel" data-panel="main" hidden={stacked && side !== null} style={cap}>
              {(teamChoices.length > 1 || teamGone) && (
                <label className="menu-machine">
                  <Building2 size={ICON_SIZE.inline} aria-hidden="true" />
                  <span className="muted small">Paid by</span>
                  <select
                    data-row
                    aria-label="Team whose keys pay"
                    value={view.teamId ?? ""}
                    onChange={(event) => view.setConfig({ teamId: Number(event.target.value) })}
                  >
                    {teamGone && <option value={view.teamId ?? ""}>A team you're no longer in</option>}
                    {teamChoices.map((team) => (
                      <option key={team.id} value={team.id}>
                        {team.label}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              {pinnedList(pinned, current).map((pin) => {
                const isCurrent = current !== null && samePin(pin, current);
                // The chat's own model may be a machine's, listed by its machine.
                const source = isCurrent ? currentSource : pin.provider;
                const model = find(source, pin.model);
                const listed = source !== null && modelLists.get(source).status === "ready";
                const label =
                  isCurrent && onMachine
                    ? modelMachine === undefined
                      ? modelMachines.status === "ready"
                        ? "machine unavailable"
                        : ""
                      : machineLabel(modelMachine)
                    : labelOf(pin.provider);
                return (
                  <button
                    key={`${pin.provider} ${pin.model}`}
                    type="button"
                    className="menu-row"
                    data-row
                    aria-current={isCurrent ? "true" : undefined}
                    aria-disabled={model === undefined ? "true" : undefined}
                    title={pin.model}
                    onClick={() => {
                      if (model === undefined) return;
                      if (isCurrent && onMachine && view.modelMachineId !== null) {
                        choose(pickOnMachine(view.modelMachineId, model, view.effort));
                      } else {
                        pick(pin.provider, model);
                      }
                    }}
                    onPointerEnter={hover(null)}
                  >
                    <span className="row-name">{model?.name ?? pin.model}</span>
                    <span className="muted small">{model === undefined && listed ? "not listed" : label}</span>
                    <Check className="tick" size={ICON_SIZE.menu} aria-hidden="true" />
                  </button>
                );
              })}
              {onMachine && modelMachine === undefined && modelMachines.status === "ready" && (
                <p className="menu-note error">
                  This chat's model machine was removed or isn't shared with its team now; pick another.
                </p>
              )}
              {modelMachine !== undefined && !modelMachine.online && (
                <p className="menu-note muted small">
                  {modelMachine.owner === null ? (
                    <>
                      {modelMachine.name} is offline: start <code>director-machine run</code> there.
                    </>
                  ) : (
                    `${machineLabel(modelMachine)} is offline.`
                  )}
                </p>
              )}
              {pins.pins.status === "error" && (
                <p className="menu-note error">Couldn't load your pins: {pins.pins.message}</p>
              )}
              {pins.pins.status === "ready" && pinned.length === 0 && (
                <p className="menu-note muted small">Pin models from More models.</p>
              )}
              {currentModel !== undefined && (currentModel.efforts.length > 0 || view.effort !== null) && (
                <>
                  <hr />
                  <button
                    type="button"
                    className="menu-row"
                    data-row
                    data-opens="thinking"
                    aria-expanded={side === "thinking"}
                    aria-controls={`${id}-side`}
                    onClick={() => openSide("thinking", false)}
                    onPointerEnter={hover("thinking")}
                  >
                    <span className="row-name">Thinking</span>
                    <span className="muted">{level}</span>
                    <ChevronRight size={ICON_SIZE.menu} aria-hidden="true" />
                  </button>
                </>
              )}
              <hr />
              <button
                type="button"
                className="menu-row"
                data-row
                data-opens="more"
                aria-expanded={side === "more"}
                aria-controls={`${id}-side`}
                onClick={() => openSide("more", false)}
                onPointerEnter={hover("more")}
              >
                <span className="row-name">More models</span>
                <ChevronRight size={ICON_SIZE.menu} aria-hidden="true" />
              </button>
            </div>
            {side === "thinking" && currentModel !== undefined && (
              <div
                className="menu-panel"
                data-panel="thinking"
                id={`${id}-side`}
                role="group"
                aria-label="Thinking"
                style={cap}
                onPointerEnter={keepSide}
              >
                {back}
                {[null, ...levelChoices(currentModel, view.effort)].map((choice) => (
                  <button
                    key={choice ?? "default"}
                    type="button"
                    className="menu-row"
                    data-row
                    aria-current={view.effort === choice ? "true" : undefined}
                    onClick={() => setLevel(choice)}
                  >
                    <span className="row-name">
                      {choice !== null
                        ? EFFORT_LABELS[choice]
                        : currentModel.default_effort === null
                          ? "Default"
                          : `Default (${EFFORT_LABELS[currentModel.default_effort].toLowerCase()})`}
                    </span>
                    <Check className="tick" size={ICON_SIZE.menu} aria-hidden="true" />
                  </button>
                ))}
              </div>
            )}
            {side === "more" && (
              <div
                className="menu-panel more"
                data-panel="more"
                id={`${id}-side`}
                role="group"
                aria-label="More models"
                style={cap}
                onPointerEnter={keepSide}
              >
                {back}
                <input
                  type="search"
                  className="menu-search"
                  data-row
                  aria-label="Search models"
                  placeholder="Search models"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                {pins.error !== null && (
                  <p role="alert" className="menu-note error">
                    Couldn't save your pins: {pins.error}
                  </p>
                )}
                <div className="menu-scroll">
                  {known.map(moreSection)}
                  {offering.map(machineSection)}
                </div>
              </div>
            )}
          </>
        )}
      </div>
    </>
  );
}
