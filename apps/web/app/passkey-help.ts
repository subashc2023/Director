// Help for a sign-in whose passkey this device can't reach (`plans/sign-in-anywhere.md`,
// piece 2): what to turn on, for the providers the account's passkeys are in, on this kind of
// device. The steps are each system's own; a provider the daemon couldn't name gets the general
// line.

/** The kinds of device whose steps differ. */
export type DeviceKind = "apple" | "android" | "computer";

/** This device's kind, from its User-Agent; an iPad asking for desktop pages says Mac but has touch. */
export function deviceKind(userAgent: string, touchPoints: number): DeviceKind {
  if (/iPhone|iPad/.test(userAgent) || (/Macintosh/.test(userAgent) && touchPoints > 1)) return "apple";
  if (/Android/.test(userAgent)) return "android";
  return "computer";
}

/** Password managers that act as a phone's passkey provider once it's turned on. */
const MANAGERS = ["Bitwarden", "1Password", "Dashlane"];

/** One line for each of `providers`, then one for anything else, for a `device`. */
export function passkeyHelp(providers: readonly string[], device: DeviceKind): string[] {
  const lines = providers.map((provider) => line(provider, device));
  lines.push(
    device === "computer"
      ? "A passkey on your phone: choose to use a phone, and scan the code."
      : "Another password manager: turn it on as this device's passkey provider.",
  );
  return lines;
}

function line(provider: string, device: DeviceKind): string {
  if (MANAGERS.includes(provider)) {
    if (device === "apple") return `${provider}: in Settings → General → AutoFill & Passwords, turn on ${provider}.`;
    if (device === "android") return `${provider}: in Settings → Passwords, passkeys & accounts, choose ${provider}.`;
    return `${provider}: sign in to its browser extension.`;
  }
  switch (provider) {
    case "iCloud Keychain":
      return device === "apple"
        ? "iCloud Keychain: sign in to iCloud with the same Apple Account, with Passwords on."
        : "iCloud Keychain: it's on your Apple devices. On a computer, choose to use a phone and scan with your iPhone.";
    case "Google Password Manager":
      return device === "android"
        ? "Google Password Manager: use the same Google account on this phone."
        : "Google Password Manager: use Chrome, signed in to the same Google account.";
    case "Samsung Pass":
      return "Samsung Pass: it's on your Samsung phone.";
    default:
      return `${provider}: it stays on the computer that made it.`;
  }
}
