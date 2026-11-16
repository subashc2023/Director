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
