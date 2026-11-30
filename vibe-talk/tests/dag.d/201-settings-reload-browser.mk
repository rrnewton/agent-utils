.PHONY: settings-reload-browser
# `#2577`: a setting changed just before a reload stands across it. Pass BINARY=path to walk another vibe-talk server
# build.
settings-reload-browser:
	python3 tests/settings_reload_browser.py $(if $(BINARY),--binary $(BINARY))
