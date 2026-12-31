//! English and Hindi texts matching KS-Suite's `lang/hindi-terms.json` glossary.

use crate::settings::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    AppName,
    QuickAccess,
    Drives,
    NotConnected,
    ColName,
    ColSize,
    ColKind,
    ColDate,
    KindImages,
    KindFilms,
    KindMusic,
    KindDocuments,
    KindArchives,
    KindFolder,
    KindFile,
    SearchPlaceholder,
    ScopeThisFolder,
    ScopeEverywhere,
    NewTab,
    CloseTab,
    SplitPane,
    Copy,
    Move,
    Paste,
    Rename,
    Delete,
    DeletePermanent,
    OpenFolder,
    Settings,
    ThemeLight,
    ThemeDark,
    ThemeSystem,
    Cancel,
    Replace,
    KeepBoth,
    Skip,
    ApplyAll,
    Confirm,
    Pause,
    Resume,
    ReadOnlyWarning,
    PermanentDeleteWarning,
    NoRecycleBinWarning,
    CloudHydrateWarning,
    InvalidNameError,
    IntoSelfError,
    DiskFullError,
    HelperTimeoutError,
    CountingSumSuffix,
}

pub fn tr(lang: Language, key: Key) -> &'static str {
    match lang {
        Language::English => en(key),
        Language::Hindi => hi(key),
    }
}

fn en(key: Key) -> &'static str {
    match key {
        Key::AppName => "Kosh Explorer",
        Key::QuickAccess => "Quick access",
        Key::Drives => "Drives",
        Key::NotConnected => "Not connected",
        Key::ColName => "Name",
        Key::ColSize => "Size",
        Key::ColKind => "Kind",
        Key::ColDate => "Date",
        Key::KindImages => "Images",
        Key::KindFilms => "Films",
        Key::KindMusic => "Music",
        Key::KindDocuments => "Documents",
        Key::KindArchives => "Archives",
        Key::KindFolder => "Folder",
        Key::KindFile => "File",
        Key::SearchPlaceholder => "Search files…",
        Key::ScopeThisFolder => "This folder",
        Key::ScopeEverywhere => "Everywhere",
        Key::NewTab => "New tab",
        Key::CloseTab => "Close tab",
        Key::SplitPane => "Split",
        Key::Copy => "Copy",
        Key::Move => "Move",
        Key::Paste => "Paste",
        Key::Rename => "Rename",
        Key::Delete => "Delete",
        Key::DeletePermanent => "Delete permanently",
        Key::OpenFolder => "Open folder",
        Key::Settings => "Settings",
        Key::ThemeLight => "Light",
        Key::ThemeDark => "Dark",
        Key::ThemeSystem => "System default",
        Key::Cancel => "Cancel",
        Key::Replace => "Replace",
        Key::KeepBoth => "Keep both",
        Key::Skip => "Skip",
        Key::ApplyAll => "Do the same for all others",
        Key::Confirm => "Continue",
        Key::Pause => "Pause",
        Key::Resume => "Resume",
        Key::ReadOnlyWarning => "This file is read-only. Replace or delete it anyway?",
        Key::PermanentDeleteWarning => "Delete permanently? This cannot be undone.",
        Key::NoRecycleBinWarning => "This drive has no Recycle Bin. Delete for good?",
        Key::CloudHydrateWarning => "This file is only in the cloud. Download it now?",
        Key::InvalidNameError => "This name cannot be used on this system.",
        Key::IntoSelfError => "A folder cannot be copied or moved into itself.",
        Key::DiskFullError => "Not enough free space on the destination drive.",
        Key::HelperTimeoutError => "Windows shell helper stopped responding and was closed.",
        Key::CountingSumSuffix => "+",
    }
}

/// Everyday Hindi matching ks-utility's glossary (`lang/hindi-terms.json`):
/// `तुरंत खोलें`, `साइज़`, `तस्वीरें`, `फ़ोल्डर`, `फ़ाइल`, `खोजें`, `रद्द करें`, `डिलीट करें`, `तारीख`, `रोकें`, `फिर शुरू करें`.
fn hi(key: Key) -> &'static str {
    match key {
        Key::AppName => "कोष एक्सप्लोरर",
        Key::QuickAccess => "तुरंत खोलें",
        Key::Drives => "ड्राइव",
        Key::NotConnected => "जुड़ा नहीं है",
        Key::ColName => "नाम",
        Key::ColSize => "साइज़",
        Key::ColKind => "प्रकार",
        Key::ColDate => "तारीख",
        Key::KindImages => "तस्वीरें",
        Key::KindFilms => "फ़िल्में",
        Key::KindMusic => "संगीत",
        Key::KindDocuments => "दस्तावेज़",
        Key::KindArchives => "आर्काइव",
        Key::KindFolder => "फ़ोल्डर",
        Key::KindFile => "फ़ाइल",
        Key::SearchPlaceholder => "फ़ाइलें खोजें…",
        Key::ScopeThisFolder => "इस फ़ोल्डर में",
        Key::ScopeEverywhere => "हर जगह",
        Key::NewTab => "नया टैब",
        Key::CloseTab => "टैब बंद करें",
        Key::SplitPane => "बांटें",
        Key::Copy => "कॉपी करें",
        Key::Move => "ले जाएं",
        Key::Paste => "पेस्ट करें",
        Key::Rename => "नाम बदलें",
        Key::Delete => "हटाएं",
        Key::DeletePermanent => "हमेशा के लिए डिलीट करें",
        Key::OpenFolder => "फ़ोल्डर खोलें",
        Key::Settings => "सेटिंग्स",
        Key::ThemeLight => "लाइट",
        Key::ThemeDark => "डार्क",
        Key::ThemeSystem => "सिस्टम डिफ़ॉल्ट",
        Key::Cancel => "रद्द करें",
        Key::Replace => "बदलें",
        Key::KeepBoth => "दोनों रखें",
        Key::Skip => "छोड़ें",
        Key::ApplyAll => "बाकी सभी के लिए भी यही करें",
        Key::Confirm => "आगे बढ़ें",
        Key::Pause => "रोकें",
        Key::Resume => "फिर शुरू करें",
        Key::ReadOnlyWarning => "यह फ़ाइल रीड-ओनली है। क्या फिर भी बदलें या डिलीट करें?",
        Key::PermanentDeleteWarning => "हमेशा के लिए डिलीट करें? इसे वापस नहीं लाया जा सकता।",
        Key::NoRecycleBinWarning => "इस ड्राइव में रीसाइकल बिन नहीं है। क्या हमेशा के लिए डिलीट करें?",
        Key::CloudHydrateWarning => "यह फ़ाइल केवल क्लाउड में है। क्या अभी डाउनलोड करें?",
        Key::InvalidNameError => "यह नाम इस सिस्टम पर इस्तेमाल नहीं किया जा सकता।",
        Key::IntoSelfError => "किसी फ़ोल्डर को उसी के अंदर कॉपी या ले जाया नहीं जा सकता।",
        Key::DiskFullError => "चुने हुए ड्राइव में पर्याप्त जगह नहीं है।",
        Key::HelperTimeoutError => "Windows शेल हेल्पर ने जवाब देना बंद कर दिया और उसे बंद कर दिया गया।",
        Key::CountingSumSuffix => "+",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hindi_matches_ks_suite_glossary() {
        assert_eq!(tr(Language::Hindi, Key::QuickAccess), "तुरंत खोलें");
        assert_eq!(tr(Language::Hindi, Key::KindImages), "तस्वीरें");
        assert_eq!(tr(Language::Hindi, Key::ColSize), "साइज़");
        assert_eq!(tr(Language::Hindi, Key::ColDate), "तारीख");
        assert_eq!(tr(Language::Hindi, Key::Cancel), "रद्द करें");
        assert_eq!(tr(Language::Hindi, Key::KindFolder), "फ़ोल्डर");
        assert_eq!(tr(Language::Hindi, Key::KindFile), "फ़ाइल");
        assert!(!tr(Language::Hindi, Key::AppName).is_empty());
    }
}
