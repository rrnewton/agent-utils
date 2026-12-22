.PHONY: reply-bridges-browser
reply-bridges-browser:
	python3 tests/reply_bridges_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
