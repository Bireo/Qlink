!macro NSIS_HOOK_POSTINSTALL
  ; Force Windows Explorer shell to immediately refresh desktop & Start Menu shortcut icons
  System::Call 'shell32.dll::SHChangeNotify(i 0x08000000, i 0x0000, p 0, p 0)'
!macroend
