# Local semantic archive indexing and search

Text indexing, local semantic embeddings, OCR, and audio/video transcription are separate opt-in settings. All are disabled in the default configuration. Their derived SQLite caches are private, rebuildable, and isolated by source type. `localvault semantic-index` leaves each disabled cache untouched.

Configure text and semantic indexing plus a local embedding executable and model in `config/config.yaml`:

```yaml
semantic_archive:
  index_dir: E:\LocalVault\index\semantic
  text_index_enabled: false
  semantic_enabled: false
  embedding_executable: ''
  embedding_model: ''
  ocr_enabled: false
  ocr_executable: ''
  transcription_enabled: false
  transcription_executable: ''
  transcription_model: ''
```

Set `text_index_enabled: true` to index supported local text files from the read-only catalog and Gmail message text. Supported file types are `.csv`, `.htm`, `.html`, `.ini`, `.json`, `.log`, `.md`, `.rst`, `.text`, `.toml`, `.txt`, `.xml`, `.yaml`, and `.yml`. Text files are limited to 4 MiB, catalogued Gmail body text to 4,194,304 characters, and indexed text is split into bounded 8,000-character chunks with 256 characters of overlap. Unsupported types and encodings are reported without changing source data. Gmail body text comes from the existing local catalog or a catalogued `.eml` file, with subject and sender retained as searchable context.

Set `semantic_enabled: true` only with an explicit absolute path to a local executable and a local model file. The adapter receives one JSON request on stdin (`schema` and `text`) and must return one JSON object on stdout with a numeric `embedding` vector. L-Vault invokes the configured executable directly with an argument array and `shell=False`, does not select a provider or download a model, and itself makes no network requests. It rejects missing, non-local, linked, or non-file paths, invalid JSON, non-finite values, empty vectors, and vectors larger than 4,096 dimensions. Adapter calls are limited to 120 seconds, inputs to 1 MiB, and output to 128 KiB. A configured local program remains under the operator's control and could implement its own network behavior; use an adapter and model you trust.

Each embedded chunk stores the SHA-256 fingerprints of the executable and model, but not their paths. Query embeddings only compare against chunks with the same model fingerprint. If semantic processing is disabled, its adapter is unavailable, or query embedding fails, search uses lexical retrieval from the available private indexes. `localvault semantic-search "query text" --root E:\LocalVault --top-k 10` emits JSON with the source reference, cache metadata, lexical/vector scores, and evidence label (`lexical`, `vector`, or `hybrid`) so the retrieval basis is visible.

Text, OCR, and transcription caches rebuild independently through the existing bounded staging and checkpoint mechanism. A rebuild replays the checkpointed prefix to verify that its input is unchanged before continuing. A stale source, unavailable adapter, or failed embedding prevents publication and preserves the previous complete cache. OCR, transcription, and semantic embeddings can be enabled separately; semantic embeddings can be added to OCR/transcription output without enabling text indexing.

Set `ocr_enabled: true` and `ocr_executable` to an absolute path for a local Tesseract executable to index `.bmp`, `.jpeg`, `.jpg`, `.png`, `.tif`, `.tiff`, and `.webp` images. Set `transcription_enabled: true`, `transcription_executable` to a local OpenAI Whisper CLI executable, and `transcription_model` to a local model checkpoint file to transcribe supported audio/video files such as `.avi`, `.flac`, `.m4a`, `.mkv`, `.mov`, `.mp3`, `.mp4`, `.mpeg`, `.ogg`, `.opus`, `.wav`, `.webm`, and `.wma`. The Whisper CLI accepts a checkpoint path directly and writes to a chosen output directory; see the [upstream CLI and setup instructions](https://github.com/openai/whisper/blob/main/README.md#command-line-usage). Whisper also requires a local `ffmpeg` executable for decoding audio/video, as described in its [upstream setup instructions](https://github.com/openai/whisper#setup). The model must already be present locally; a model name that could trigger a download is not accepted. No OCR/transcription package is installed by L-vault, and the command does not send source content to a remote service.

Run the configured processors with:

```powershell
localvault semantic-index --root E:\LocalVault
```

The command reads the local catalog in read-only mode and only processes paths resolving under `vault/`. It copies each source into a temporary subdirectory inside the protected index directory before invoking an engine, uses argument arrays with `shell=False`, discards engine diagnostics, and removes temporary inputs and outputs at the end. It does not write or rename source archive files. The derived `ocr.sqlite` and `transcription.sqlite` databases live under `index_dir`; the existing semantic archive storage checks require private local permissions. On POSIX, the command creates this directory with owner-only permissions. On Windows, create `index_dir` first with a protected private ACL for the current user, then enable either processor; L-vault will fail closed if the existing Windows permission check does not accept it. Extracted text follows that same protected-cache boundary.

Each indexed chunk records its stable catalog reference, media type, processing kind, engine name, engine SHA-256, source SHA-256, optional MIME type, and (for transcription) the local model SHA-256. Local executable and model paths are not stored in chunk metadata. OCR and transcription use separate caches, so disabling one does not rebuild or clear the other.

The command reports `unsupported` for unrecognized file extensions, `unavailable` when an enabled local executable/model or source is missing, `stale_source` when a catalog hash no longer matches the source, and `failed` when processing times out, exits unsuccessfully, or produces invalid/oversized text. Failed or unavailable items do not publish a partial rebuild for that processor, preserving its last complete cache. Individual media files are limited to 2 GiB, extracted text to 100,000 characters, and each engine call to 60 minutes. Resuming a rebuild replays and reprocesses the checkpointed source prefix to verify it matches the prior input, as documented for the semantic archive core.

Synthetic tests use disposable fixture files and fake local runners; they do not invoke real engines or read a live vault.

A real local embedding model and its runtime behavior still require manual acceptance on the target machine.
