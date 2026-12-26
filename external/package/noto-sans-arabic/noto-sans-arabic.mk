################################################################################
#
# noto-sans-arabic
#
# The font the UI falls back to for Arabic (matte_app::fonts loads it). One
# file of the project's monthly release, which carries every script.
#
################################################################################

NOTO_SANS_ARABIC_VERSION = 2026.12.01
NOTO_SANS_ARABIC_SOURCE = NotoSansArabic-Medium.ttf
NOTO_SANS_ARABIC_FONTS = https://raw.githubusercontent.com/notofonts/notofonts.github.io/noto-monthly-release-$(NOTO_SANS_ARABIC_VERSION)/fonts
NOTO_SANS_ARABIC_SITE = $(NOTO_SANS_ARABIC_FONTS)/NotoSansArabic/unhinted/ttf
NOTO_SANS_ARABIC_EXTRA_DOWNLOADS = $(NOTO_SANS_ARABIC_FONTS)/LICENSE
NOTO_SANS_ARABIC_LICENSE = OFL-1.1
NOTO_SANS_ARABIC_LICENSE_FILES = LICENSE

define NOTO_SANS_ARABIC_EXTRACT_CMDS
	cp $(NOTO_SANS_ARABIC_DL_DIR)/$(NOTO_SANS_ARABIC_SOURCE) $(NOTO_SANS_ARABIC_DL_DIR)/LICENSE $(@D)/
endef

define NOTO_SANS_ARABIC_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0644 $(@D)/$(NOTO_SANS_ARABIC_SOURCE) $(TARGET_DIR)/usr/share/matte/fonts/$(NOTO_SANS_ARABIC_SOURCE)
	$(INSTALL) -D -m 0644 $(@D)/LICENSE $(TARGET_DIR)/usr/share/matte/fonts/NotoSansArabic-LICENSE.txt
endef

$(eval $(generic-package))
