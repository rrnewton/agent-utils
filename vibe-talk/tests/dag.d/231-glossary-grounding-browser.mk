.PHONY: glossary-grounding-browser
glossary-grounding-browser:
	python3 tests/glossary_grounding_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
