# Release lane

This repository carries one product's release lane narrowly. The inherited AGENTS.md rule says
"No registry, remote, publish, or network distribution — ever"; that rule binds the harness's own
distribution channels and stays closed here too. What this repository adds, narrowly, is the product's
release:

- signed CDN artifacts and `latest.json`, verify-before-trust,
- install scripts whose first-install trust trusts the distribution domain on first install, never more,
- the product's public website and its docs checks.

Nothing else relaxes: no crates.io publishing, no remote registry, no network CI against external
services until separately authorized. Release builds stay locked/offline after the pinned crates
are fetched from crates.io as the workspace gates require; the signing and CDN steps wrap the
built artifact, not a new distribution channel of this harness.
