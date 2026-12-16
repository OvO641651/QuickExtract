# quickextract-worker

Standalone Windows worker. Binary name: `quickextract-worker.exe`.

Reads UTF-8 JSON Lines on stdin and emits one JSON object per request on stdout. It does not log to stdout. EOF exits; malformed lines produce an error response and processing continues.

Request:

```json
{"id":"job-1","input":"C:\\in","output":"C:\\out","password":null,"overwrite":false,"limits":{"max_bytes":10737418240,"max_entries":100000,"max_depth":8},"media":"all","keep_other":true,"delete_source":false,"engine":"auto"}
```

`input` may be one ZIP or a directory recursively containing ZIP files. `media` is `all`, `image`, or `video`; when `keep_other` is false only matching extensions are written. `engine` is accepted as `auto`; the built-in engine is reported as `rust-zip`. Passwords are held only in the request process and never echoed.

Response:

```json
{"id":"job-1","ok":true,"report":{"entries":1,"bytes":12,"outputs":["C:\\out\\a.zip\\x.txt"],"archive_count":1,"source_count":1,"skipped":0,"engine":"rust-zip"},"error":null}
```

On failure `ok` is false, `report` is omitted, and `error` contains a human-readable reason. The core rejects absolute/parent traversal paths, Windows reserved names, symlink-following during discovery, input/output aliasing, and applies byte/member/depth limits. Files are staged before publication and temporary staging is removed on success or failure.
