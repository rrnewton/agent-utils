.PHONY: short-ref-forms-browser
short-ref-forms-browser:
	python3 tests/short_ref_forms_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
