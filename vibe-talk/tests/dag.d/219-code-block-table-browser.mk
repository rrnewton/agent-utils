.PHONY: code-block-table-browser
code-block-table-browser:
	python3 tests/code_block_table_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
