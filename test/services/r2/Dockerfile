# Miniflare (local Cloudflare R2) for the r2:// test tier. See server.mjs.
FROM node:26-slim@sha256:d1bc497dd8ceb2b022365a924f667bca16d1cfe64079911ede70f426a8346818

WORKDIR /app
COPY package.json package-lock.json ./
# workerd's postinstall only fetches its platform binary from the lockfile's
# optional dependencies; nothing else runs install scripts that matter here.
RUN npm ci --omit=dev --no-audit --no-fund && npm cache clean --force
COPY server.mjs ./

USER node
ENV R2_READY_FILE=/tmp/r2-ready
CMD ["node", "server.mjs"]
