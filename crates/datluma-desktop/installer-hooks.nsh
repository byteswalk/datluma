; 覆盖安装前清掉旧版的网页资源和 Java 运行时：文件名带哈希，不清会一版一版攒下来。
; 先确认程序已退出，免得用户取消安装后旧版缺文件。clients\jdbc 不动。
!macro NSIS_HOOK_PREINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  RMDir /r "$INSTDIR\web"
  RMDir /r "$INSTDIR\clients\jre"
  RMDir /r "$INSTDIR\clients\bridge"
!macroend
