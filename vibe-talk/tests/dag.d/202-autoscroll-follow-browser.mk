.PHONY: autoscroll-follow-browser
# `#2585`: autoplay's follow-scroll keeps the row being read in the middle third. Pass WEB_ROOT=dir to serve another
# copy of the page.
autoscroll-follow-browser:
	python3 tests/autoscroll_follow_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT))
