import { CHAT_WIDTH, setPrefs, usePrefs, type Theme } from "../prefs";

export const handle = { title: "Settings" };

const THEMES: { id: Theme; label: string }[] = [
  { id: "system", label: "System" },
  { id: "light", label: "Light" },
  { id: "dark", label: "Dark" },
];

/** Settings of this device, not of your account: they live in the browser and apply at once. */
export default function SettingsPage() {
  const { theme, chatWidth } = usePrefs();
  return (
    <>
      <p className="muted">Saved in this browser only.</p>

      <fieldset className="setting">
        <legend>Appearance</legend>
        <div className="radios">
          {THEMES.map((option) => (
            <label key={option.id}>
              <input
                type="radio"
                name="theme"
                value={option.id}
                checked={theme === option.id}
                onChange={() => setPrefs({ theme: option.id })}
              />
              {option.label}
            </label>
          ))}
        </div>
      </fieldset>

      <div className="setting">
        <label htmlFor="chat-width">Chat width</label>
        <div className="range-row">
          <input
            id="chat-width"
            type="range"
            min={CHAT_WIDTH.min}
            max={CHAT_WIDTH.max}
            step={CHAT_WIDTH.step}
            value={chatWidth}
            onChange={(event) => setPrefs({ chatWidth: event.target.valueAsNumber })}
          />
          <output htmlFor="chat-width">{chatWidth} rem</output>
        </div>
        <p className="muted">How wide the conversation and the message box are.</p>
      </div>
    </>
  );
}
