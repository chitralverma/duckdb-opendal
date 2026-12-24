# Miniflare (local Cloudflare R2) for the r2:// test tier. See server.mjs.
FROM node:26-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e

WORKDIR /app
COPY package.json package-lock.json ./
# workerd's postinstall only fetches its platform binary from the lockfile's
# optional dependencies; nothing else runs install scripts that matter here.
RUN npm ci --omit=dev --no-audit --no-fund && npm cache clean --force
# workerd's rustls verifier needs CA roots at startup; node:*-slim ships none.
RUN node -e "process.stdout.write(require('node:tls').rootCertificates.join('\n') + '\n')" > /app/ca.pem
COPY server.mjs ./

USER node
ENV R2_READY_FILE=/tmp/r2-ready
ENV SSL_CERT_FILE=/app/ca.pem
CMD ["node", "server.mjs"]
