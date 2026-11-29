#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub fn toggle(self) -> Self {
        match self {
            Self::Zh => Self::En,
            Self::En => Self::Zh,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zh => "中文",
            Self::En => "EN",
        }
    }
}

pub struct Tr {
    pub lang: Lang,
}

impl Tr {
    pub fn new(lang: Lang) -> Self {
        Self { lang }
    }

    pub fn t(&self, key: &str) -> String {
        match self.lang {
            Lang::Zh => zh(key).to_string(),
            Lang::En => en(key).to_string(),
        }
    }

    pub fn tf(&self, key: &str, a: impl ToString) -> String {
        self.t(key).replace("{0}", &a.to_string())
    }

    pub fn tf2(&self, key: &str, a: impl ToString, b: impl ToString) -> String {
        self.t(key)
            .replace("{0}", &a.to_string())
            .replace("{1}", &b.to_string())
    }
}

fn zh(key: &str) -> &str {
    match key {
        "app_subtitle" => "Windows B档 · Neutron 对标",
        "import_files" => "导入文件",
        "import_folder" => "导入文件夹",
        "search" => "搜索",
        "ready" => "导入本地音乐开始使用",
        "imported_files" => "已导入 {0} 个文件",
        "imported_folder" => "已从文件夹导入 {0} 首",
        "playing" => "正在播放：{0}",
        "library" => "资料库（{0} 首）",
        "folders" => "资料库",
        "all_tracks" => "全部音乐",
        "favorites" => "最爱",
        "album_rated" => "已将专辑设为 {0} 星（{1} 首）",
        "rate_album_hint" => "左键：本曲  ·  右键：整张专辑",
        "playlist" => "播放列表",
        "dsp_tab" => "DSP",
        "lib_tab" => "库",
        "now_playing" => "正在播放",
        "settings" => "设置",
        "theme" => "主题",
        "theme_black" => "黑色",
        "theme_warm" => "暖色",
        "theme_blue" => "蓝色",
        "font_section" => "字体",
        "clear_library" => "清空资料库",
        "settings_hint" => "DSP/均衡与语言/主题/输出/字体均在本页。导入文件夹为快速扫描（封面优先读 cover.jpg，内嵌封面在播放时再解析）。",
        "importing" => "正在导入…",
        "title" => "标题",
        "artist" => "艺人",
        "album" => "专辑",
        "rating" => "喜好",
        "library_restored" => "已恢复资料库（{0} 首）",
        "folder" => "路径",
        "no_cover" => "无封面",
        "tracks_in_folder" => "当前目录 {0} 首",
        "dsp" => "DSP",
        "volume" => "音量",
        "preamp" => "前级 dB",
        "balance" => "平衡",
        "eq" => "均衡器",
        "flat" => "平坦",
        "bass" => "低音",
        "rock" => "摇滚",
        "vocal" => "人声",
        "classical" => "古典",
        "jazz" => "爵士",
        "pop" => "流行",
        "lyrics" => "歌词",
        "lyrics_loading" => "正在查找歌词…",
        "lyrics_none" => "暂无歌词",
        "lyrics_local" => "本地歌词",
        "lyrics_network" => "在线歌词",
        "crossfeed" => "交叉馈送",
        "xf_mix" => "交叉混合",
        "surround" => "环绕",
        "compressor" => "压缩器",
        "alc" => "ALC 响度补偿",
        "mono" => "单声道",
        "phase" => "相位反转",
        "swap_lr" => "左右对调",
        "subsonic" => "次声保护",
        "ultrasonic" => "超声保护",
        "output" => "输出",
        "prefer_exclusive" => "优先 WASAPI 独占",
        "lyrics_show" => "显示歌词",
        "lyrics_hide" => "隐藏歌词",
        "dsd_output" => "DSD 输出",
        "dsd_mode_pcm" => "转 PCM（兼容）",
        "dsd_mode_dop" => "DoP 直出（WASAPI 独占）",
        "dsd_dop_hint" => "DoP：DSD 以标记 PCM 送入支持 DSD 的 DAC（含多数索尼 USB/ASIO 设备）。EQ 在此模式下旁路。",
        "asio_drivers" => "本机 ASIO 驱动",
        "asio_none" => "未检测到 ASIO 驱动",
        "asio_sony_ok" => "已检测到索尼/ASIO 驱动，可与 DoP 直出配合使用",
        "shared" => "共享",
        "exclusive" => "独占",
        "shuffle" => "随机",
        "repeat" => "循环",
        "repeat_seq" => "顺序",
        "repeat_all" => "列表",
        "repeat_one" => "单曲",
        "ab_a" => "已标记 A 点，再按一次标记 B",
        "ab_on" => "A-B 复读已开启",
        "ab_off" => "A-B 已关闭",
        "lang" => "语言",
        "b_note" => "B档：本地书库 + float DSP + WASAPI；DSF/DFF（PCM 或 DoP 直出）与 SACD ISO（立体声→PCM）。ASIO 原生 DSD 比特流需本地 ASIO SDK 编译；当前以 DoP 对接索尼等 DSD DAC。",
        "unknown_artist" => "未知艺人",
        "unknown_album" => "未知专辑",
        "unknown_genre" => "未分类",
        "local" => "本地",
        "audio_filter" => "音频",
        "font_ok" => "已加载中文字体：{0}",
        "font_missing" => "未找到系统中文字体，中文可能显示为 □",
        "exclusive_win_only" => "WASAPI 独占仅 Windows 可用；当前为共享输出（cpal）。",
        _ => key,
    }
}

fn en(key: &str) -> &str {
    match key {
        "app_subtitle" => "Windows B-tier · Neutron-aligned",
        "import_files" => "Import files",
        "import_folder" => "Import folder",
        "search" => "Search",
        "ready" => "Import audio to begin",
        "imported_files" => "Imported {0} file(s)",
        "imported_folder" => "Imported {0} track(s) from folder",
        "playing" => "Playing {0}",
        "library" => "Library ({0} tracks)",
        "folders" => "Library",
        "all_tracks" => "All music",
        "favorites" => "Favorites",
        "album_rated" => "Album set to {0}★ ({1} tracks)",
        "rate_album_hint" => "L-click: track  ·  R-click: whole album",
        "playlist" => "Playlist",
        "dsp_tab" => "DSP",
        "lib_tab" => "LIB",
        "now_playing" => "Now playing",
        "settings" => "Settings",
        "theme" => "Theme",
        "theme_black" => "Black",
        "theme_warm" => "Warm",
        "theme_blue" => "Blue",
        "font_section" => "Fonts",
        "clear_library" => "Clear library",
        "settings_hint" => "DSP/EQ plus language/theme/output/fonts are all here. Folder import is a fast scan (cover.jpg first; embedded art resolves on play).",
        "importing" => "Importing…",
        "title" => "Title",
        "artist" => "Artist",
        "album" => "Album",
        "rating" => "Rating",
        "library_restored" => "Restored library ({0} tracks)",
        "folder" => "Path",
        "no_cover" => "No cover",
        "tracks_in_folder" => "{0} tracks in folder",
        "dsp" => "DSP",
        "volume" => "Volume",
        "preamp" => "Preamp dB",
        "balance" => "Balance",
        "eq" => "EQ",
        "flat" => "Flat",
        "bass" => "Bass",
        "rock" => "Rock",
        "vocal" => "Vocal",
        "classical" => "Classical",
        "jazz" => "Jazz",
        "pop" => "Pop",
        "lyrics" => "Lyrics",
        "lyrics_loading" => "Looking up lyrics…",
        "lyrics_none" => "No lyrics",
        "lyrics_local" => "Local lyrics",
        "lyrics_network" => "Online lyrics",
        "crossfeed" => "Crossfeed",
        "xf_mix" => "XF mix",
        "surround" => "Surround",
        "compressor" => "Compressor",
        "alc" => "ALC",
        "mono" => "Mono",
        "phase" => "Phase invert",
        "swap_lr" => "Swap L/R",
        "subsonic" => "Subsonic HPF",
        "ultrasonic" => "Ultrasonic LPF",
        "output" => "Output",
        "prefer_exclusive" => "Prefer WASAPI Exclusive",
        "lyrics_show" => "Show lyrics",
        "lyrics_hide" => "Hide lyrics",
        "dsd_output" => "DSD output",
        "dsd_mode_pcm" => "Convert to PCM",
        "dsd_mode_dop" => "DoP direct (WASAPI Exclusive)",
        "dsd_dop_hint" => "DoP sends marker-encoded DSD to DSD-capable DACs (incl. many Sony USB/ASIO devices). EQ is bypassed in this mode.",
        "asio_drivers" => "Installed ASIO drivers",
        "asio_none" => "No ASIO drivers detected",
        "asio_sony_ok" => "Sony/ASIO driver detected — use with DoP direct out",
        "shared" => "Shared",
        "exclusive" => "Exclusive",
        "shuffle" => "Shuffle",
        "repeat" => "Repeat",
        "repeat_seq" => "Seq",
        "repeat_all" => "All",
        "repeat_one" => "One",
        "ab_a" => "A marker set — press again for B",
        "ab_on" => "A-B loop on",
        "ab_off" => "A-B off",
        "lang" => "Language",
        "b_note" => "B-tier: library + float DSP + WASAPI; DSF/DFF (PCM or DoP) and SACD ISO (2ch→PCM). Native ASIO DSD bitstream needs a local ASIO SDK build; DoP works with Sony and similar DSD DACs.",
        "unknown_artist" => "Unknown Artist",
        "unknown_album" => "Unknown Album",
        "unknown_genre" => "Unknown",
        "local" => "Local",
        "audio_filter" => "Audio",
        "font_ok" => "CJK font loaded: {0}",
        "font_missing" => "No system CJK font found; Chinese may show as □",
        "exclusive_win_only" => "WASAPI Exclusive is Windows-only; this build uses shared output (cpal).",
        _ => key,
    }
}
