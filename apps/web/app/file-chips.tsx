import { FileText, X } from "lucide-react";
import { imageType } from "./attachments";
import type { FileInfo } from "./bindings/FileInfo";
import { ICON_SIZE } from "./icons";
import { formatBytes } from "./storage";

/** Where a chat's stored file is served (`GET /api/sessions/:id/files/:file`). */
export function fileUrl(sessionId: number, file: number): string {
  return `/api/sessions/${sessionId}/files/${file}`;
}

/**
 * A file on its way into a message: its thumbnail or an icon, its name and size or why it can't
 * be sent, and × to take it off.
 */
export function FileChip({
  name,
  size,
  preview,
  problem,
  onRemove,
}: {
  name: string;
  /** Its size, or "Reading…" while it is read. */
  size: string;
  preview: string | null;
  problem: string | null;
  onRemove: () => void;
}) {
  return (
    <li className={problem === null ? "file-chip" : "file-chip refused"}>
      {preview === null ? (
        <FileText size={ICON_SIZE.inline} aria-hidden="true" />
      ) : (
        <img src={preview} alt="" />
      )}
      <span className="file-name" title={name}>
        {name}
      </span>
      {problem === null ? <span className="muted small">{size}</span> : <span className="error small">{problem}</span>}
      <button type="button" className="icon-btn" aria-label={`Remove ${name}`} title="Remove" onClick={onRemove}>
        <X size={ICON_SIZE.inline} aria-hidden="true" />
      </button>
    </li>
  );
}

/** A sent message's files: images as thumbnails that open full size, the rest as chips that download. */
export function MessageFiles({ sessionId, files }: { sessionId: number; files: FileInfo[] }) {
  return (
    <ul className="msg-files" aria-label="Files">
      {files.map((file) => {
        const url = fileUrl(sessionId, file.id);
        return (
          <li key={file.id}>
            {imageType(file.kind) === null ? (
              <a className="file-chip" href={url} download={file.name}>
                <FileText size={ICON_SIZE.inline} aria-hidden="true" />
                <span className="file-name">{file.name}</span>
                <span className="muted small">{formatBytes(file.bytes)}</span>
              </a>
            ) : (
              <a className="file-thumb" href={url} target="_blank" rel="noreferrer" title={file.name}>
                <img src={url} alt={file.name} loading="lazy" />
              </a>
            )}
          </li>
        );
      })}
    </ul>
  );
}
