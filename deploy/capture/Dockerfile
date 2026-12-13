# Extend the pinned Firecrawl service with its existing guarded browser context.
FROM renderer
COPY capture.ts /tmp/capture.ts
RUN cat /tmp/capture.ts >> api.ts && ./node_modules/.bin/tsc
CMD ["node", "dist/api.js"]
