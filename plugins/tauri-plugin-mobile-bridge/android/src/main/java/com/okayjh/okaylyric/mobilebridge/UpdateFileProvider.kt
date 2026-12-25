package com.okayjh.okaylyric.mobilebridge

import androidx.core.content.FileProvider

/**
 * 专用更新包 FileProvider 子类，避免与主应用清单默认 FileProvider 合并冲突。
 */
class UpdateFileProvider : FileProvider()
