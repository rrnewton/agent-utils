.PHONY: pinned-archived-browser
# `#2613 vibe-talk-pinned-archived-style` in a real Chromium at 1280x800 (dark) and 412x915 (light).
pinned-archived-browser:
	python3 tests/pinned_archived_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT)) $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
