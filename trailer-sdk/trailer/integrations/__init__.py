"""trailer 训练框架集成(软导入:框架库未安装时导入对应子模块会得到清晰报错)。

- trailer.integrations.huggingface — transformers / TRL(TrainerCallback + report_to 注册)
- trailer.integrations.verl       — verl Tracking 后端(TrailerAdapter + register())
- trailer.integrations.areal      — AReaL StatsLogger(enable() 拦截)

用法见 docs/训练框架集成方案.md 与文档站 integrations 页。
"""
