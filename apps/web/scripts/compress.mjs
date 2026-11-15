// Writes a Brotli (.br) and a gzip (.gz) copy beside each file of the client build, which
// directord sends to browsers that accept them (tower-http's precompressed ServeDir). Runs after
// `react-router build`, which empties build/client first, so no copy outlives the file it was
// made from.
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

const root = fileURLToPath(new URL("../build/client/", import.meta.url));
// A copy saving less than this isn't worth a second file: images and icons are compressed
// already, and the server sends the original when there's no copy.
const MIN_SAVING = 0.1;

const totals = { files: 0, original: 0, br: 0, gz: 0 };
for (const name of readdirSync(root, { recursive: true })) {
  const path = join(root, name);
  if (name.endsWith(".br") || name.endsWith(".gz") || !statSync(path).isFile()) continue;
  const original = readFileSync(path);
  const br = brotliCompressSync(original, {
    params: {
      [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY,
      [constants.BROTLI_PARAM_SIZE_HINT]: original.length,
    },
  });
  const gz = gzipSync(original, { level: constants.Z_BEST_COMPRESSION });
  const worth = (copy) => copy.length <= original.length * (1 - MIN_SAVING);
  if (!worth(br) && !worth(gz)) continue;
  totals.files += 1;
  totals.original += original.length;
  totals.br += worth(br) ? br.length : original.length;
  totals.gz += worth(gz) ? gz.length : original.length;
  if (worth(br)) writeFileSync(`${path}.br`, br);
  if (worth(gz)) writeFileSync(`${path}.gz`, gz);
}

const kb = (bytes) => `${Math.round(bytes / 1024)} KB`;
console.log(
  `compressed ${totals.files} files: ${kb(totals.original)} → ${kb(totals.br)} brotli, ${kb(totals.gz)} gzip`,
);
