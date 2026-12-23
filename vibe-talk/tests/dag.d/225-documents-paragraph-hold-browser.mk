.PHONY: documents-paragraph-hold-browser
# The lit paragraph's hold in a huge document (`#3398`) against the real server binary:
# arrivals, reflows, jumps, and a reader who scrolls away, on a desk and a phone.
documents-paragraph-hold-browser:
	python3 tests/documents_paragraph_hold_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
