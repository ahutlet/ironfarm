Stand-ins for `huggingface_hub` and `zstandard`, for tests/farm.rs: a dataset
that is a folder ($FAKE_HUB), and connections that break on request (a file
`fail-<step>` in it makes that step fail once).
