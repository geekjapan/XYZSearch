# Extend the pinned Firecrawl service with its existing guarded browser context.
FROM renderer
COPY capture.ts sessions.ts /tmp/
COPY visibility.cjs visibility.d.cts accessibility.cjs accessibility.d.cts ./
# Check the actual socket addresses as well as Firecrawl's pre-flight DNS lookup.
RUN sed -i 's/return { upstreamProxyUrl: buildUpstreamProxyUrl() };/return { dnsLookup: publicLookup };/; /serviceWorkers: .block.,/a\    acceptDownloads: false,' api.ts && grep -q 'dnsLookup: publicLookup' api.ts && grep -q 'acceptDownloads: false' api.ts && \
    cat /tmp/capture.ts /tmp/sessions.ts >> api.ts && ./node_modules/.bin/tsc && cp visibility.cjs accessibility.cjs dist/
CMD ["node", "dist/api.js"]
