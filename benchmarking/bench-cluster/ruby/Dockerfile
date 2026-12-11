# 3.3.14 fixes Ruby's Nov 2026 Regexp and case-conversion advisories (GHSA-34m4-m9fh-gqp5).
FROM ruby:3.3.14-bookworm@sha256:ee10e54a2f6f8c726fc9bcccd1a1fc130117533a9442618c9ac7c2b753d58a9a

WORKDIR /app

COPY . .

RUN gem install statsig

CMD ["ruby", "main.rb"]