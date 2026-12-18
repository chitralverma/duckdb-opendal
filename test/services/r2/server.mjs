// Miniflare (the workerd-based simulator behind `wrangler dev`) simulates R2 for the `r2://` test tier.
// It serves the R2 S3-compatible API at /cdn-cgi/local/r2/s3/<bucket> when the bucket has `dev.experimentalS3Credentials`.
// It applies R2 rules: equal-size multipart parts, header screening and error codes.
//
// By default, that endpoint answers only loopback Host headers, so a sidecar cannot seed the bucket over S3.
// This script writes the fixtures through the Workers binding, not through OpenDAL.

import { existsSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Miniflare } from "miniflare";

const port = Number(process.env.R2_PORT ?? "8787");
const buckets = (process.env.R2_BUCKETS ?? "warehouse").split(/\s+/).filter(Boolean);
const s3Credentials = {
  accessKeyId: process.env.R2_ACCESS_KEY_ID ?? "r2-test-access-key",
  secretAccessKey: process.env.R2_SECRET_ACCESS_KEY ?? "r2-test-secret-key",
};
const fixturesDir = process.env.R2_FIXTURES_DIR ?? "/fixtures";
const readyFile = process.env.R2_READY_FILE ?? "/tmp/r2-ready";

const binding = (bucket) => `BUCKET_${bucket.toUpperCase().replace(/[^A-Z0-9]/g, "_")}`;

rmSync(readyFile, { force: true });

const mf = new Miniflare({
  host: "0.0.0.0",
  port,
  // Do not fetch Request.cf data from Cloudflare at startup.
  cf: false,
  enableDevRegistry: false,
  workers: [
    {
      config: {
        name: "",
        compatibilityDate: "2026-12-08",
        manifest: {
          mainModule: "index.mjs",
          modules: {
            "index.mjs": {
              type: "esm",
              contents: `export default { fetch() { return new Response("opendal r2 test tier"); } };`,
            },
          },
        },
        env: Object.fromEntries(
          buckets.map((name) => [
            binding(name),
            { type: "r2", name, dev: { experimentalS3Credentials: s3Credentials } },
          ]),
        ),
      },
    },
  ],
});
await mf.ready;

const shutdown = async () => {
  await mf.dispose();
  process.exit(0);
};
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);

let seeded = 0;
if (buckets.length > 0 && existsSync(fixturesDir)) {
  const bucket = await mf.getR2Bucket(binding(buckets[0]));
  for (const name of readdirSync(fixturesDir).sort()) {
    const path = join(fixturesDir, name);
    if (!statSync(path).isFile()) continue;
    await bucket.put(`external/${name}`, readFileSync(path));
    seeded += 1;
  }
}

writeFileSync(readyFile, "ready\n");
console.log(
  `r2: serving ${buckets.join(", ")} on :${port}/cdn-cgi/local/r2/s3 ` +
    `(${seeded} fixtures under ${buckets[0]}/external/)`,
);
