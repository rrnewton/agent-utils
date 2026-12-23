.PHONY: documents-bookmark-browser
# The document bookmark (`#3400`) against the real server binary: the
# bar's icon, Auto's slot while a read stands, and the synced line on a
# fresh device. Pass SCREENSHOTS=dir to keep PNGs.
documents-bookmark-browser:
	python3 tests/documents_bookmark_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
