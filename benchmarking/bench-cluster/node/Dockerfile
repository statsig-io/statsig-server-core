FROM node:22.24.0-bookworm@sha256:a9d1a8d55c021ed343f07bf360b214da01a663c00e1ea1ab925e64b296611a31 AS builder
WORKDIR /app
COPY . .

ARG RELEASE_TAG
RUN npm install express @statsig/statsig-node-core@${RELEASE_TAG} statsig-node@latest tsx

FROM node:22.24.0-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070
WORKDIR /app
COPY --from=builder /app/node_modules ./node_modules
COPY . .
RUN npm config set update-notifier false

CMD ["sh", "run.sh"]