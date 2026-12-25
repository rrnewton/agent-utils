.PHONY: reader-bar-browser
reader-bar-browser:
	python3 tests/reader_bar_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
