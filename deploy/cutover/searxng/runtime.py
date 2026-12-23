"""Start SearXNG with a secret that is generated for each run."""
import os
import secrets

BIN = '/usr/local/searxng/.venv/bin/granian'
os.environ['SEARXNG_SECRET'] = secrets.token_hex(32)
os.execv(BIN, [BIN, '--host', '0.0.0.0', '--port', '8080', '--workers', '1',
               '--interface', 'wsgi', 'searx.webapp:app'])
