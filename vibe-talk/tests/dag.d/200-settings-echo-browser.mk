.PHONY: settings-echo-browser
# `#2576`: a setting moved back while its push is on the wire stands against that push's answer and its frame. Pass
# BINARY=path to walk another vibe-talk server build.
settings-echo-browser:
	python3 tests/settings_echo_browser.py $(if $(BINARY),--binary $(BINARY))
