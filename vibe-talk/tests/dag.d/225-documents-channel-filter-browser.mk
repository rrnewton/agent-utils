.PHONY: documents-channel-filter-browser
# `#3417 docs-channel-filter` against the real server binary: the bar's one channel
# selector over Documents, All first, the list scoped on the server, and Fetch at the
# phone filter row's right end so the selector keeps its Channel box.
documents-channel-filter-browser:
	python3 tests/documents_channel_filter_browser.py
