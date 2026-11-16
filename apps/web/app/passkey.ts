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
 * Makes a passkey with the daemon's `options` (`AddingPasskey.options`), asking the user's
 * authenticator, and returns it for `POST /api/me/passkeys/finish`. Throws the browser's error
 * when the user cancels or the page isn't on the passkeys' domain.
 */
export async function createPasskey(options: {
  publicKey: PublicKeyCredentialCreationOptionsJSON;
}): Promise<RegistrationResponseJSON> {
  const json = options.publicKey;
  const created = await navigator.credentials.create({
    publicKey: {
      rp: json.rp,
      user: { id: bytes(json.user.id), name: json.user.name, displayName: json.user.displayName },
      challenge: bytes(json.challenge),
      pubKeyCredParams: json.pubKeyCredParams,
      timeout: json.timeout,
      excludeCredentials: json.excludeCredentials?.map(descriptor),
      authenticatorSelection: json.authenticatorSelection,
    },
  });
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
