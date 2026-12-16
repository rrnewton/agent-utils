.PHONY: discuss-thread-links-browser
# `#3225 vibe-talk-discuss-summary-links` in Chromium. Pass SCREENSHOTS=dir to keep PNGs.
discuss-thread-links-browser:
	python3 tests/discuss_thread_links_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
