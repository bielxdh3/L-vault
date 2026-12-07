# Issue #8 private-vault relevance acceptance

This is an owner-only check of semantic relevance against the owner's real
archive. Run it on the owner's machine; this procedure does not authorize an
agent or reviewer to open the vault. Keep query text, expected-source mappings,
result text, filenames, source references, chunk IDs, paths, screenshots, and
raw output local. Issue #8 remains open until its owner acceptance gates are
met.

## Acceptance basis

[Issue #8](https://github.com/bielxdh3/L-vault/issues/8) requires conceptually
related items to be retrievable without exact query-word overlap, and each
result to identify its source and give a useful reason for the match. The issue
sets no fixed sample size, recall percentage, or result-rank cutoff. Before
searching, the owner chooses a representative query set and a `top_k` value
(the command accepts 1 through 50); apply the same choices to every query.

Accept these two criteria only when every predeclared conceptual query returns
at least one preidentified relevant source within the selected `top_k`, and
every returned result resolves to its source and gives the owner a useful match
basis. A source reference, evidence label, or score alone is not automatically
a useful explanation; if the result does not explain itself well enough for
the owner to trust it, record the criterion as not met. Do not change the
queries, targets, or `top_k` after seeing results and count the same run as a
pass.

This procedure covers only the real-archive relevance and result-explanation
criteria. The other Issue #8 criteria remain supported by their engineering
and generated-fixture evidence and require their own review where applicable.

## Owner procedure

1. Confirm the L-Vault revision and that semantic indexing is enabled with a
   local embedding executable and model the owner trusts. L-Vault itself makes
   no network requests, but a configured local executable remains under the
   operator's control; do not use an adapter that may send data elsewhere.
2. Before searching, privately select representative archived items and write
   down the expected source for each query. Phrase each query by concept and
   confirm privately that its distinctive terms do not appear in the expected
   source. Keep this mapping on the owner machine; do not paste it into a
   shared chat, issue, PR, or repo.
3. Choose `top_k` in advance. In a trusted local PowerShell session, enter the
   query and vault root at prompts so neither is part of the saved command
   line:

   ```powershell
   $query = Read-Host 'Enter one predeclared local-only query'
   $root = Read-Host 'Enter the local vault root'
   localvault semantic-search $query --root $root --top-k 10
   Remove-Variable query, root
   ```

   Replace `10` with the preselected value if needed. Keep the terminal and its
   output local: the JSON includes source references, chunk IDs, extracted
   text, and metadata. Do not redirect it to a shared log or repository file.
4. For each query, compare the results with the private expected-source list.
   Record whether an expected source appeared within `top_k`. For every
   returned result, resolve its source locally and decide whether the reported
   retrieval basis is useful. The CLI exposes `source_ref`, `evidence`,
   `lexical_score`, and `vector_score` alongside the result text and metadata;
   do not copy those per-result values into shared evidence.
5. Mark the run accepted only if all predeclared queries meet the retrieval
   criterion and every returned result has a resolvable source and useful
   match basis. Otherwise record `fail` or `blocked` and keep the owner gate
   open. Do not include a narrative that could reveal private content.
6. If a public status update is needed, fill only the aggregate fields below
   after reviewing the finished record for leakage. Keep the detailed mapping
   and unredacted output under the owner's existing private controls.

## Sanitized aggregate evidence template

This is a blank schema, not a completed run. Values must remain aggregate;
do not add free-text fields or per-query/per-result records.

```json
{
  "schema_version": 1,
  "evidence_type": "issue8_private_vault_relevance",
  "run_at_utc": null,
  "build_revision": null,
  "top_k": null,
  "query_count": null,
  "conceptual_queries_without_distinctive_term_overlap": null,
  "queries_with_expected_source_in_top_k": null,
  "results_reviewed": null,
  "results_with_resolvable_source": null,
  "results_with_useful_match_basis": null,
  "owner_acceptance": "not_run",
  "owner_attested": false,
  "private_content_included": false
}
```

For a shared record, `owner_acceptance` is `pass`, `fail`, or `blocked`.
Never include query text, document names or contents, source references, chunk
IDs, vault or index paths, per-result scores, model or executable fingerprints,
raw errors, logs, or screenshots. `build_revision` is the application commit;
it is not a vault identifier.

## Scope of existing Docker evidence

The [Issue #8 Docker evidence log](issue-8-docker-e2e.md) records an actual
scoped Docker run over generated synthetic fixtures, including semantic
queries, rebuild/resume, processor controls, Linux permissions, and project-
scoped teardown. It reports zero project-labeled containers and volumes after
cleanup. That run exercises the harness and implementation with fictional
content; it does not establish relevance on the owner's archive or Windows
NTFS ACL behavior, and it does not replace this owner-only check.
