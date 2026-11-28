// Files on messages (plans/chat-attachments.md): what the message box checks before sending. The
// daemon checks every file again (`files::check`) and has the last word; these mirror its rules so
// a file's chip says what's wrong before anything is sent.
import type { FileKind } from "./bindings/FileKind";
import type { Reads } from "./bindings/Reads";

/** A message's most files, and most bytes of them together (`files::MAX_FILES`, `MAX_MESSAGE_BYTES`). */
export const MAX_FILES = 10;
export const MAX_MESSAGE_BYTES = 25_000_000;
/** The biggest file of any kind (a PDF): one past it isn't read at all, as the daemon doesn't. */
export const MAX_FILE_BYTES = 20_000_000;
/** A PNG, JPEG or WebP whose long edge is past this is scaled down to it before it's sent. */
export const SCALE_TO = 2_000;

/** What the file picker offers. Any UTF-8 text is taken whatever its name; these are the usual. */
export const ACCEPT = [
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "application/pdf",
  "text/*",
  ".md",
  ".csv",
  ".json",
  ".yaml",
  ".yml",
  ".toml",
  ".log",
].join(",");

/** Each kind's limit and how a file over it is refused (`files::check`). */
const LIMITS: Record<FileKind, readonly [number, string]> = {
  png: [5_000_000, "Over 5 MB"],
  jpeg: [5_000_000, "Over 5 MB"],
  gif: [5_000_000, "Over 5 MB"],
  webp: [5_000_000, "Over 5 MB"],
  pdf: [MAX_FILE_BYTES, "Over 20 MB"],
  text: [256_000, "Over 256 KB"],
};

const IMAGE_TYPES: Partial<Record<FileKind, string>> = {
  png: "image/png",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
};

/** An image kind's media type; null for a PDF or text. */
export function imageType(kind: FileKind): string | null {
  return IMAGE_TYPES[kind] ?? null;
}

/**
 * The kind `bytes` are, as the daemon tells (`FileKind::sniff`): by their magic bytes, else UTF-8
 * text with no NUL whose root element isn't `<svg` (a picture that can carry script). Null for
 * anything else.
 */
export function sniff(bytes: Uint8Array): FileKind | null {
  // `null` matches any byte.
  const starts = (...magic: (number | null)[]) => magic.every((byte, i) => byte === null || bytes[i] === byte);
  if (starts(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return "png";
  if (starts(0xff, 0xd8, 0xff)) return "jpeg";
  if (starts(0x47, 0x49, 0x46, 0x38, 0x37, 0x61) || starts(0x47, 0x49, 0x46, 0x38, 0x39, 0x61)) return "gif";
  if (starts(0x52, 0x49, 0x46, 0x46, null, null, null, null, 0x57, 0x45, 0x42, 0x50)) return "webp";
  if (starts(0x25, 0x50, 0x44, 0x46, 0x2d)) return "pdf";
  if (bytes.includes(0)) return null;
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    // A fatal decoder throws only on bytes that aren't UTF-8.
    return null;
  }
  return isSvg(text) ? null : "text";
}

/** Whether `text`'s root element is `<svg`, after white space, XML declarations, comments and doctypes. */
function isSvg(text: string): boolean {
  const skipped: readonly (readonly [string, string])[] = [
    ["<?", "?>"],
    ["<!--", "-->"],
    ["<!", ">"],
  ];
  let rest = text;
  for (;;) {
    rest = rest.trimStart();
    const skip = skipped.find(([open]) => rest.startsWith(open));
    if (skip === undefined) break;
    const [open, close] = skip;
    const end = rest.indexOf(close, open.length);
    rest = end === -1 ? "" : rest.slice(end + close.length);
  }
  return rest.slice(0, 4).toLowerCase() === "<svg";
}

/** Why the daemon would refuse a file of `kind` and `size` bytes, in a few words; null: it wouldn't. */
export function problemOf(kind: FileKind | null, size: number): string | null {
  if (size > MAX_FILE_BYTES) return "Over 20 MB";
  if (size === 0) return "Empty";
  if (kind === null) return "Images, PDFs and text only";
  const [limit, over] = LIMITS[kind];
  return size > limit ? over : null;
}

/** Why the chat's model can't take a file of `kind` (`Reads::refusal`); null when it can or may. */
export function readsProblem(kind: FileKind, reads: Reads | null): string | null {
  if (kind === "text") return null;
  if (kind === "pdf") return reads?.pdfs === false ? "Model can't read PDFs" : null;
  return reads?.images === false ? "Model can't read images" : null;
}

/** Why the daemon would refuse a message with files of these sizes together; null: it wouldn't. */
export function messageProblem(sizes: number[]): string | null {
  if (sizes.length > MAX_FILES) return `At most ${MAX_FILES} files`;
  if (sizes.reduce((sum, size) => sum + size, 0) > MAX_MESSAGE_BYTES) return "Over 25 MB together";
  return null;
}

/**
 * The size to scale an image of `kind` to before it's sent, its long edge at SCALE_TO; null to
 * send it as it is. A GIF is never scaled, so an animated one keeps its frames.
 */
export function scaledSize(kind: FileKind, width: number, height: number): { width: number; height: number } | null {
  if (kind !== "png" && kind !== "jpeg" && kind !== "webp") return null;
  const long = Math.max(width, height);
  if (long <= SCALE_TO) return null;
  const scale = SCALE_TO / long;
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

/** A file read for the message box (`readFile`). */
export interface ReadFile {
  /** Null for a kind the daemon refuses. */
  kind: FileKind | null;
  /** Its size as it would be sent: after scaling. */
  bytes: number;
  /** Standard base64 (`NewFile.data`); "" when it can't be sent. */
  data: string;
  /** An image's thumbnail, as a data: URL (the page's policy allows those). */
  preview: string | null;
  /** Why it can't be sent, from its bytes (`problemOf`). */
  problem: string | null;
}

/**
 * `file` read for sending: an image opened (one the browser can't open is refused, since a model
 * couldn't either) and, when big, scaled; then checked and turned into base64.
 */
export async function readFile(file: File): Promise<ReadFile> {
  if (file.size > MAX_FILE_BYTES) {
    return { kind: null, bytes: file.size, data: "", preview: null, problem: problemOf(null, file.size) };
  }
  let bytes = new Uint8Array(await file.arrayBuffer());
  let kind = sniff(bytes);
  if (kind !== null && imageType(kind) !== null) {
    const scaled = await scale(file, kind);
    if (scaled !== null) {
      bytes = new Uint8Array(await scaled.arrayBuffer());
      // A browser that can't write the type writes a PNG instead.
      kind = sniff(bytes);
    }
  }
  const problem = problemOf(kind, bytes.length);
  if (kind === null || problem !== null) return { kind, bytes: bytes.length, data: "", preview: null, problem };
  const type = imageType(kind);
  const url = await dataUrl(new Blob([bytes], { type: type ?? "application/octet-stream" }));
  return {
    kind,
    bytes: bytes.length,
    data: url.slice(url.indexOf(",") + 1),
    preview: type === null ? null : url,
    problem,
  };
}

/** `image`, of `kind`, scaled down to `scaledSize` in its own type; null when it needn't be. */
async function scale(image: Blob, kind: FileKind): Promise<Blob | null> {
  const bitmap = await createImageBitmap(image);
  try {
    const size = scaledSize(kind, bitmap.width, bitmap.height);
    if (size === null) return null;
    const canvas = new OffscreenCanvas(size.width, size.height);
    const context = canvas.getContext("2d");
    if (context === null) throw new Error("This browser can't scale images");
    context.imageSmoothingQuality = "high";
    context.drawImage(bitmap, 0, 0, size.width, size.height);
    return await canvas.convertToBlob({ type: imageType(kind) ?? undefined, quality: 0.9 });
  } finally {
    bitmap.close();
  }
}

/** `blob` as a data: URL, read natively. */
function dataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") resolve(reader.result);
      else reject(new Error("The file didn't read as text"));
    };
    reader.onerror = () => reject(reader.error ?? new Error("The file couldn't be read"));
    reader.readAsDataURL(blob);
  });
}
