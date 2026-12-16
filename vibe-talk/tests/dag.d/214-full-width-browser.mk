.PHONY: full-width-browser
# `#3221 vibe-talk-full-width-messages` in a real Chromium: full-width phone rows, the
# unclassified banner, and classifying the bot it opens. Pass SCREENSHOTS=dir to keep PNGs.
full-width-browser:
	python3 tests/full_width_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
