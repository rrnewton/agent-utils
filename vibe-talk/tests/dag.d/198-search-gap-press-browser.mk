.PHONY: search-gap-press-browser
# `#2552` in a real Chromium at 412x915 (touch), 1280x800 and 1920x1080: a press on a search's
# unmatched line holds what stands just above the opened stretch within 0.5 px. Pass
# WEB_ROOT=dir to run it against another copy of the page, and SCREENSHOTS=dir to keep a PNG
# of each press, before and after.
search-gap-press-browser:
	python3 tests/search_gap_press_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT)) $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
