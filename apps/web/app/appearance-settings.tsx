import {
  CHAT_WIDTH,
  type Corners,
  setPrefs,
  shownMode,
  type Theme,
  type ToolStyle,
  type UserStyle,
  usePrefs,
} from "./prefs";
import { Segmented } from "./segmented";
import { ACCENTS, PALETTES, type Palette, type ThemeMode } from "./themes";

const MODES: { id: Theme; label: string }[] = [
  { id: "system", label: "System" },
  { id: "light", label: "Light" },
  { id: "dark", label: "Dark" },
];

const TOOL_STYLE_OPTIONS: { id: ToolStyle; label: string }[] = [
  { id: "quiet", label: "Quiet" },
  { id: "block", label: "Green block" },
  { id: "outline", label: "Outlines" },
];

const TINT_OPTIONS: { id: "tinted" | "plain"; label: string }[] = [
  { id: "tinted", label: "Tinted" },
  { id: "plain", label: "Plain" },
];

const CORNER_OPTIONS: { id: Corners; label: string }[] = [
  { id: "square", label: "Square" },
  { id: "round", label: "Round" },
];

const USER_STYLE_OPTIONS: { id: UserStyle; label: string }[] = [
  { id: "bubble", label: "Filled" },
  { id: "outline", label: "Outline" },
];

/** Settings of this device, not of the account: they live in the browser and apply at once. */
export function AppearanceSettings() {
  const prefs = usePrefs();
  const mode = shownMode(prefs.theme);
  const accent = ACCENTS.find((a) => a.id === prefs.accent);
  return (
    <>
      <p className="muted small">Saved on this device.</p>
      <Choice legend="Mode" options={MODES} value={prefs.theme} onChange={(theme) => setPrefs({ theme })} />
      <PalettePicker mode="dark" selected={prefs.darkPalette} accentFill={accent?.dark} />
      <PalettePicker mode="light" selected={prefs.lightPalette} accentFill={accent?.light} />
      <fieldset className="setting">
        <legend>Accent</legend>
        <div className="accents">
          {ACCENTS.map((option) => (
            <label key={option.id} title={option.label}>
              <input
                type="radio"
                name="accent"
                checked={prefs.accent === option.id}
                onChange={() => setPrefs({ accent: option.id })}
              />
              <span className="accent-dot" style={{ background: mode === "light" ? option.light : option.dark }} />
              {option.label}
            </label>
          ))}
        </div>
      </fieldset>
      <Choice
        legend="Backgrounds"
        options={TINT_OPTIONS}
        value={prefs.tinted ? "tinted" : "plain"}
        onChange={(value) => setPrefs({ tinted: value === "tinted" })}
      />
      <Choice
        legend="Corners"
        options={CORNER_OPTIONS}
        value={prefs.corners}
        onChange={(corners) => setPrefs({ corners })}
      />
      <Choice
        legend="Tool calls that worked"
        options={TOOL_STYLE_OPTIONS}
        value={prefs.toolStyle}
        onChange={(toolStyle) => setPrefs({ toolStyle })}
      />
      <Choice
        legend="Your messages"
        options={USER_STYLE_OPTIONS}
        value={prefs.userStyle}
        onChange={(userStyle) => setPrefs({ userStyle })}
      />
      <div className="setting">
        <label htmlFor="chat-width">Chat width</label>
        <div className="range-row">
          <input
            id="chat-width"
            type="range"
            min={CHAT_WIDTH.min}
            max={CHAT_WIDTH.max}
            step={CHAT_WIDTH.step}
            value={prefs.chatWidth}
            onChange={(event) => setPrefs({ chatWidth: event.target.valueAsNumber })}
          />
          <output htmlFor="chat-width">{prefs.chatWidth} rem</output>
        </div>
      </div>
    </>
  );
}

/** A setting with a few choices, under its name. */
function Choice<T extends string>({
  legend,
  options,
  value,
  onChange,
}: {
  legend: string;
  options: readonly { id: T; label: string }[];
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <fieldset className="setting">
      <legend>{legend}</legend>
      <Segmented label={legend} options={options} value={value} onChange={onChange} />
    </fieldset>
  );
}

function PalettePicker({ mode, selected, accentFill }: { mode: ThemeMode; selected: string; accentFill?: string }) {
  return (
    <fieldset className="setting">
      <legend>{mode === "dark" ? "Dark palette" : "Light palette"}</legend>
      <div className="palettes">
        {PALETTES.filter((palette) => palette.mode === mode).map((palette) => (
          <label key={palette.id}>
            <input
              type="radio"
              name={`${mode}-palette`}
              checked={selected === palette.id}
              onChange={() => setPrefs(mode === "dark" ? { darkPalette: palette.id } : { lightPalette: palette.id })}
            />
            <PalettePreview palette={palette} accentFill={accentFill} />
            {palette.label}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

/** A thumbnail of the frame in `palette`: a bar, the page, a line of text and the accent. */
function PalettePreview({ palette, accentFill }: { palette: Palette; accentFill?: string }) {
  const { colors } = palette;
  return (
    <span className="preview" aria-hidden="true" style={{ background: colors.bg, borderColor: colors["line-strong"] }}>
      <span className="preview-bar" style={{ background: colors.surface, borderColor: colors.line }} />
      <span className="preview-text" style={{ background: colors.fg }} />
      <span className="preview-text short" style={{ background: colors["fg-muted"] }} />
      <span className="preview-dot" style={{ background: accentFill }} />
    </span>
  );
}
