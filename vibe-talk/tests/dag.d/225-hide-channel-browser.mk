.PHONY: hide-channel-browser
hide-channel-browser:
	python3 tests/hide_channel_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
