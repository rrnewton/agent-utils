.PHONY: read-start-follow-browser
# `#2527` in a real Chromium at 1280x800 and 390x844 by touch: a reader's scroll before the read's
# start is not undone by its start-follow; a page-made move still gets it. Pass WEB_ROOT=dir to run it
# against another copy of the page (main before the change pulls the reader back) and SHOTS=dir for PNGs.
read-start-follow-browser:
	python3 tests/read_start_follow_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT)) $(if $(SHOTS),--screenshots $(SHOTS))
