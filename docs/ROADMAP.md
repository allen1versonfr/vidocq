# Vidocq capability roadmap

The original rebuild plan places additional discovery features in Phase 12, Controlled Capability Expansion, beginning after the core application and benchmark are stable.

| Capability | Current state | Planned work |
|---|---|---|
| Exact-handle matching | Supported | Improve coverage, reliability, and precision |
| Username variants | Experimental, optional | Evaluate generic seed-derived transformations on controlled fixtures |
| Name/location matching | Experimental local business directory (v0.10.0) | Evaluate public business records, source evidence and ambiguous results on controlled fixtures |
| Account associations and history | Experimental local account timeline (v0.11.0) and direct association review (v0.14.0) | Evaluate authorized dated observations, supplied pair evidence, source provenance, contradictory records and artifact integrity on controlled fixtures. |
| Phone-number checks | Supported public-source lookup with offline number data (v0.32.0) | Add further public sources that permit lookups. Keep owner names limited to published listings. |
| People | Supported grouping and repeat checks (v0.32.0) | Improve hints for accounts that may belong together. The user always decides. |
| Street-address evaluation | Experimental local field validation and comparison (v0.13.0) | Validate supplied or explicitly authorized addresses and public business locations using appropriate public sources. Record source, evidence, and uncertainty. |

Street-address evaluation requires a separate supplementary dataset of synthetic, controlled, or authorized addresses, tests for ambiguity and false associations, and a review of results before enabling the capability. Private individual addresses require authorization and must remain local. Address evidence alone does not establish a person's identity.

The permanent ground-truth dataset must remain unchanged. Scoring and expected answers stay separate from discovery requests. Every new capability needs regression tests, a measured baseline, and a rollback path before release.
