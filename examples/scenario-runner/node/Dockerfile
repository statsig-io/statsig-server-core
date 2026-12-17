FROM node:22.24.0-bookworm@sha256:a9d1a8d55c021ed343f07bf360b214da01a663c00e1ea1ab925e64b296611a31 AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y jq
RUN npm install express tsx

# This next line prevent caching of the lines below it
ADD "https://www.random.org/cgi-bin/randbyte?nbytes=10&format=h" skipcache

RUN CORE_VERSION=$(npm view @statsig/statsig-node-core time --json | jq -r 'to_entries | map(select(.key | contains("-beta"))) | .[-1] | "\(.key)"') && \
    npm install @statsig/statsig-node-core@$CORE_VERSION

RUN LEGACY_VERSION=$(npm view statsig-node time --json | jq -r 'to_entries[-1] | "\(.key)"') && \
    npm install statsig-node@$LEGACY_VERSION

RUN npm list

FROM node:22.24.0-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070
WORKDIR /app
COPY --from=builder /app/node_modules ./node_modules
COPY . .
RUN npm config set update-notifier false

CMD ["npx", "tsx", "index.mts"]

