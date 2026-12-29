.PHONY: understanding-browser
understanding-browser:
	python3 tests/understanding_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
