.PHONY: glossary-hide-browser
glossary-hide-browser:
	python3 tests/glossary_hide_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
