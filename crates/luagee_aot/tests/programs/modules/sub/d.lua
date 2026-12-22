local _PATH = (...):gsub('%.d$','')
print(_PATH)
return require(_PATH .. '.a')
