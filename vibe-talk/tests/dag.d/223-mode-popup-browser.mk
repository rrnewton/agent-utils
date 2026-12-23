.PHONY: mode-popup-browser
mode-popup-browser:
	python3 tests/mode_popup_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
