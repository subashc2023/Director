// The browser's half of passkeys: the daemon's options, JSON with binary fields in unpadded
// base64url, to what `navigator.credentials` takes, and its answers back to JSON. Written out
// rather than through PublicKeyCredential.parseCreationOptionsFromJSON, which not every browser
// has yet.

/** `text`, unpadded base64url, as bytes. */
function bytes(text: string): ArrayBuffer {
  const base64 = text.replace(/-/g, "+").replace(/_/g, "/");
  const padded = base64.padEnd(Math.ceil(base64.length / 4) * 4, "=");
  return Uint8Array.from(atob(padded), (char) => char.charCodeAt(0)).buffer;
}

/** `buffer` as unpadded base64url. */
function base64url(buffer: ArrayBuffer): string {
  let binary = "";
  for (const byte of new Uint8Array(buffer)) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function descriptor(json: PublicKeyCredentialDescriptorJSON): PublicKeyCredentialDescriptor {
  return { type: "public-key", id: bytes(json.id) };
}

/**
 * Signs the daemon's sign-in `options` (`SignInAnswer`'s `passkey` step) with one of the
 * account's passkeys, asking the user's authenticator, and returns the answer for
 * `POST /api/auth/signin/passkey`. Throws the browser's error when the user cancels.
 */
export async function getPasskey(options: {
  publicKey: PublicKeyCredentialRequestOptionsJSON;
}): Promise<AuthenticationResponseJSON> {
  const json = options.publicKey;
  const got = await navigator.credentials.get({
    publicKey: {
      challenge: bytes(json.challenge),
      rpId: json.rpId,
      timeout: json.timeout,
      allowCredentials: json.allowCredentials?.map(descriptor),
      // The daemon requires it whatever these options say.
      userVerification: "required",
    },
  });
  if (!(got instanceof PublicKeyCredential) || !(got.response instanceof AuthenticatorAssertionResponse)) {
    throw new Error("The browser gave no passkey.");
  }
  const response = got.response;
  return {
    id: got.id,
    rawId: base64url(got.rawId),
    type: got.type,
    authenticatorAttachment: got.authenticatorAttachment ?? undefined,
    clientExtensionResults: {},
    response: {
      authenticatorData: base64url(response.authenticatorData),
      clientDataJSON: base64url(response.clientDataJSON),
      signature: base64url(response.signature),
      userHandle: response.userHandle === null ? undefined : base64url(response.userHandle),
    },
  };
}

/**
 * Makes a passkey with the daemon's `options` (`AddingPasskey.options`), asking the user's
 * authenticator, and returns it for `POST /api/me/passkeys/finish`. With `phone`, the browser
 * goes straight to its "use a phone" sheet (WebAuthn's `hints`); one that ignores hints still
 * offers a phone in its usual sheet. Throws the browser's error when the user cancels, the page
 * isn't on the passkeys' domain, or the authenticator holds one of the account's passkeys already
 * (`isAlreadyThere`).
 */
export async function createPasskey(
  options: { publicKey: PublicKeyCredentialCreationOptionsJSON },
  { phone = false }: { phone?: boolean } = {},
): Promise<RegistrationResponseJSON> {
  const json = options.publicKey;
  const request: PublicKeyCredentialCreationOptions & { hints?: string[] } = {
    rp: json.rp,
    user: { id: bytes(json.user.id), name: json.user.name, displayName: json.user.displayName },
    challenge: bytes(json.challenge),
    pubKeyCredParams: json.pubKeyCredParams,
    timeout: json.timeout,
    excludeCredentials: json.excludeCredentials?.map(descriptor),
    authenticatorSelection: json.authenticatorSelection,
  };
  if (phone) request.hints = ["hybrid"];
  const created = await navigator.credentials.create({ publicKey: request });
  if (!(created instanceof PublicKeyCredential) || !(created.response instanceof AuthenticatorAttestationResponse)) {
    throw new Error("The browser made no passkey.");
  }
  const response = created.response;
  const publicKey = response.getPublicKey();
  return {
    id: created.id,
    rawId: base64url(created.rawId),
    type: created.type,
    authenticatorAttachment: created.authenticatorAttachment ?? undefined,
    // The daemon asks for no extension it reads back.
    clientExtensionResults: {},
    response: {
      attestationObject: base64url(response.attestationObject),
      authenticatorData: base64url(response.getAuthenticatorData()),
      clientDataJSON: base64url(response.clientDataJSON),
      publicKey: publicKey === null ? undefined : base64url(publicKey),
      publicKeyAlgorithm: response.getPublicKeyAlgorithm(),
      transports: response.getTransports(),
    },
  };
}

/**
 * Whether `createPasskey` failed because the authenticator already holds one of the account's
 * passkeys: a phone with a synced one is ready, and needs no other.
 */
export function isAlreadyThere(cause: unknown): boolean {
  return cause instanceof DOMException && cause.name === "InvalidStateError";
}

/**
 * The AAGUID in a new passkey's authenticator data, as 32 hex digits, which names its provider
 * (iCloud Keychain, Bitwarden) for `FinishPasskey`; `null` when it carries none.
 */
export function aaguidOf(credential: RegistrationResponseJSON): string | null {
  const data = credential.response.authenticatorData;
  if (data === undefined) return null;
  const view = new Uint8Array(bytes(data));
  // The RP id's hash (32 bytes), the flags (1), the counter (4), then, when the flags say the
  // credential's data follows (0x40), its AAGUID (16).
  if (view.length < 53 || ((view[32] ?? 0) & 0x40) === 0) return null;
  return Array.from(view.subarray(37, 53), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/**
 * Whether a phone made a new passkey, through the browser's phone sheet: a cross-platform
 * authenticator reached over hybrid. A security key says USB or NFC instead, and a computer's own
 * keychain says it's the platform's.
 */
export function madeOnPhone(credential: RegistrationResponseJSON): boolean {
  return (
    credential.authenticatorAttachment === "cross-platform" && (credential.response.transports ?? []).includes("hybrid")
  );
}
