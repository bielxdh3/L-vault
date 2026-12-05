# Local semantic archive media processing

OCR and audio/video transcription are opt-in and use separately rebuildable SQLite caches. The default configuration disables both engines, and `localvault semantic-index` leaves existing caches untouched while both settings are disabled.

Configure local executables and a local Whisper checkpoint in `config/config.yaml`:

```yaml
semantic_archive:
  index_dir: E:\LocalVault\index\semantic
  ocr_enabled: false
  ocr_executable: ''
  transcription_enabled: false
  transcription_executable: ''
  transcription_model: ''
```

Set `ocr_enabled: true` and `ocr_executable` to an absolute path for a local Tesseract executable to index `.bmp`, `.jpeg`, `.jpg`, `.png`, `.tif`, `.tiff`, and `.webp` images. Set `transcription_enabled: true`, `transcription_executable` to a local OpenAI Whisper CLI executable, and `transcription_model` to a local model checkpoint file to transcribe supported audio/video files such as `.avi`, `.flac`, `.m4a`, `.mkv`, `.mov`, `.mp3`, `.mp4`, `.mpeg`, `.ogg`, `.opus`, `.wav`, `.webm`, and `.wma`. The Whisper CLI accepts a checkpoint path directly and writes to a chosen output directory; see the [upstream CLI and setup instructions](https://github.com/openai/whisper/blob/main/README.md#command-line-usage). Whisper also requires a local `ffmpeg` executable for decoding audio/video, as described in its [upstream setup instructions](https://github.com/openai/whisper#setup). The model must already be present locally; a model name that could trigger a download is not accepted. No OCR/transcription package is installed by L-vault, and the command does not send source content to a remote service.

Run the configured processors with:

```powershell
localvault semantic-index --root E:\LocalVault
```

The command reads the local catalog in read-only mode and only processes paths resolving under `vault/`. It copies each source into a temporary subdirectory inside the protected index directory before invoking an engine, uses argument arrays with `shell=False`, discards engine diagnostics, and removes temporary inputs and outputs at the end. It does not write or rename source archive files. The derived `ocr.sqlite` and `transcription.sqlite` databases live under `index_dir`; the existing semantic archive storage checks require private local permissions. On POSIX, the command creates this directory with owner-only permissions. On Windows, create `index_dir` first with a protected private ACL for the current user, then enable either processor; L-vault will fail closed if the existing Windows permission check does not accept it. Extracted text follows that same protected-cache boundary.

Each indexed chunk records its stable catalog reference, media type, processing kind, engine name, engine SHA-256, source SHA-256, optional MIME type, and (for transcription) the local model SHA-256. Local executable and model paths are not stored in chunk metadata. OCR and transcription use separate caches, so disabling one does not rebuild or clear the other.

The command reports `unsupported` for unrecognized file extensions, `unavailable` when an enabled local executable/model or source is missing, `stale_source` when a catalog hash no longer matches the source, and `failed` when processing times out, exits unsuccessfully, or produces invalid/oversized text. Failed or unavailable items do not publish a partial rebuild for that processor, preserving its last complete cache. Individual media files are limited to 2 GiB, extracted text to 100,000 characters, and each engine call to 60 minutes. Resuming a rebuild replays and reprocesses the checkpointed source prefix to verify it matches the prior input, as documented for the semantic archive core.

Synthetic tests use disposable fixture files and fake local runners; they do not invoke real engines or read a live vault.
